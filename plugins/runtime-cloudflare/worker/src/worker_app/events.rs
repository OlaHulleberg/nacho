use nacho_contracts::session::{SessionEvent, SessionMeta};
use nacho_kernel::KernelError;
use serde_json::Value;

use super::fast_sql::FastSql;

const CHUNK_BYTES: usize = 64 * 1024;
const MAX_LOG_LIMIT: usize = 4096;
const READ_LOGS: &str = "SELECT seq, data FROM logs WHERE stream = ?1 AND seq > ?2
    AND seq <= (SELECT MAX(seq) FROM logs WHERE stream = ?1) ORDER BY seq LIMIT ?3";

pub(super) struct EventPoll {
    pub session_id: String,
    pub child: Option<String>,
    pub after_seq: u64,
    pub limit: Option<usize>,
    pub may_have_children: bool,
}

impl EventPoll {
    fn id(&self) -> &str {
        self.child.as_deref().unwrap_or(&self.session_id)
    }

    fn sql_limit(&self) -> i64 {
        self.limit.map_or(-1, |n| n.min(MAX_LOG_LIMIT) as i64)
    }
}

#[derive(serde::Deserialize)]
struct LogRow {
    seq: u64,
    data: String,
}

fn serialization(err: serde_json::Error) -> KernelError {
    KernelError::Serialization(err.to_string())
}

fn event(row: LogRow, session_id: &str) -> Result<SessionEvent, KernelError> {
    let mut record: Value = serde_json::from_str(&row.data).map_err(serialization)?;
    Ok(SessionEvent {
        seq: row.seq,
        session_id: session_id.to_owned(),
        kind: record["kind"].as_str().unwrap_or_default().to_owned(),
        payload: record
            .get_mut("payload")
            .map(Value::take)
            .unwrap_or_default(),
    })
}

fn children(sql: &impl FastSql) -> Result<Vec<SessionMeta>, KernelError> {
    let mut sessions = sql
        .list_kv_json("sessions")?
        .into_iter()
        .map(|(_, val)| serde_json::from_value::<SessionMeta>(val))
        .collect::<Result<Vec<_>, _>>()
        .map_err(serialization)?;
    sessions.retain(SessionMeta::is_subagent);
    sessions.sort_by(|left, right| {
        right
            .sort_timestamp_ms()
            .cmp(&left.sort_timestamp_ms())
            .then_with(|| right.created_at_ms.cmp(&left.created_at_ms))
            .then_with(|| right.id.cmp(&left.id))
    });
    Ok(sessions)
}

struct EventPage<S, I> {
    sql: S,
    poll: EventPoll,
    rows: I,
    count: usize,
    done: bool,
}

impl<S: FastSql, I: Iterator<Item = Result<LogRow, KernelError>>> EventPage<S, I> {
    fn chunk(&mut self) -> Result<Vec<u8>, KernelError> {
        let mut bytes = Vec::new();
        if self.count == 0 {
            bytes.extend_from_slice(br#"{"events":["#);
        }
        let id = self.poll.id();
        for row in self.rows.by_ref() {
            if self.count > 0 {
                bytes.push(b',');
            }
            serde_json::to_writer(&mut bytes, &event(row?, id)?).map_err(serialization)?;
            self.count += 1;
            if bytes.len() >= CHUNK_BYTES {
                return Ok(bytes);
            }
        }
        bytes.push(b']');
        let full = self.poll.limit.is_some_and(|limit| self.count >= limit);
        if self.poll.may_have_children && !full {
            let children = children(&self.sql)?;
            if !children.is_empty() {
                bytes.extend_from_slice(br#","children":"#);
                serde_json::to_writer(&mut bytes, &children).map_err(serialization)?;
            }
        }
        bytes.push(b'}');
        self.done = true;
        Ok(bytes)
    }
}

#[cfg(target_arch = "wasm32")]
pub(super) fn response(
    sql: worker::SqlStorage,
    poll: EventPoll,
) -> Result<worker::Response, KernelError> {
    use super::{json_response, worker_failure};

    if let Some(child_id) = &poll.child {
        let meta = sql
            .read_kv_json("sessions", child_id)?
            .map(serde_json::from_value::<SessionMeta>)
            .transpose()
            .map_err(serialization)?;
        if meta.is_none_or(|m| !m.is_subagent()) {
            return json_response(&serde_json::json!({"error":"unknown_child"}), 404);
        }
    }
    let cursor = sql
        .exec(
            READ_LOGS,
            vec![
                format!("session:{}", poll.id()).into(),
                (poll.after_seq as i64).into(),
                poll.sql_limit().into(),
            ],
        )
        .map_err(worker_failure)?;
    let rows = cursor
        .next::<LogRow>()
        .map(|row| row.map_err(worker_failure));
    let page = EventPage {
        sql,
        poll,
        rows,
        count: 0,
        done: false,
    };
    page.into_response()
}

#[cfg(target_arch = "wasm32")]
impl<I: Iterator<Item = Result<LogRow, KernelError>> + 'static> EventPage<worker::SqlStorage, I> {
    fn into_response(mut self) -> Result<worker::Response, KernelError> {
        use super::worker_failure;
        use worker::Response;

        let first = self.chunk()?;
        let mut response = if self.done {
            Response::from_bytes(first)
        } else {
            let rest = std::iter::from_fn(move || {
                (!self.done).then(|| {
                    self.chunk()
                        .map_err(|err| worker::Error::RustError(err.to_string()))
                })
            });
            Response::from_stream(futures_util::stream::iter(
                std::iter::once(Ok(first)).chain(rest),
            ))
        }
        .map_err(worker_failure)?;
        response
            .headers_mut()
            .set("content-type", "application/json")
            .map_err(worker_failure)?;
        Ok(response)
    }
}

#[cfg(test)]
mod tests;
