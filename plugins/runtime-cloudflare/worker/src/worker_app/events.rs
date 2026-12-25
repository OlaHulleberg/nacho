use std::borrow::Cow;
use std::io::Write as _;

use nacho_contracts::session::{SessionEvent, SessionMeta};
use nacho_kernel::KernelError;
use serde_json::Value;
use serde_json::value::RawValue;

use super::fast_sql::FastSql;

const CHUNK_BYTES: usize = 64 * 1024;
const MIN_PAGE_BYTES: usize = 64 * 1024;
const DEFAULT_MAX_PAGE_BYTES: usize = 4 * 1024 * 1024;
const MAX_PAGE_BYTES: usize = 8 * 1024 * 1024;
const MAX_LOG_LIMIT: usize = 4096;
const READ_LOGS: &str = "SELECT seq, data FROM logs WHERE stream = ?1 AND seq > ?2
    AND seq <= (SELECT MAX(seq) FROM logs WHERE stream = ?1) ORDER BY seq LIMIT ?3";
const READ_LOGS_BEFORE: &str = "SELECT seq, data FROM logs WHERE stream = ?1 AND seq > ?2
    AND seq < ?3 ORDER BY seq DESC LIMIT ?4";

pub(super) struct EventPoll {
    pub session_id: String,
    pub child: Option<String>,
    pub after_seq: u64,
    pub before_seq: Option<u64>,
    pub limit: Option<usize>,
    pub max_bytes: Option<usize>,
    pub may_have_children: bool,
}

impl EventPoll {
    pub(super) fn device_history(
        query: nacho_contracts::session::GetEventsQuery,
    ) -> Result<Self, KernelError> {
        let Some(before) = query.before_seq.filter(|n| i64::try_from(*n).is_ok()) else {
            return Err(KernelError::plugin(
                "invalid_history",
                "Expected an upper sequence.",
            ));
        };
        Ok(Self {
            session_id: query.req.session_id,
            child: None,
            after_seq: query.req.after_seq.min(before),
            before_seq: Some(before),
            limit: Some(query.req.limit.unwrap_or(100).min(128)),
            max_bytes: Some(2 * 1024 * 1024),
            may_have_children: false,
        })
    }

    fn id(&self) -> &str {
        self.child.as_deref().unwrap_or(&self.session_id)
    }

    fn effective_limit(&self) -> Option<usize> {
        self.limit.map(|n| n.min(MAX_LOG_LIMIT))
    }

    fn sql_limit(&self) -> i64 {
        self.effective_limit()
            .map_or(-1, |n| n.saturating_add(1) as i64)
    }

    fn byte_budget(&self) -> usize {
        self.max_bytes.map_or(DEFAULT_MAX_PAGE_BYTES, |n| {
            n.clamp(MIN_PAGE_BYTES, MAX_PAGE_BYTES)
        })
    }
}

#[derive(serde::Deserialize)]
struct LogRow {
    seq: u64,
    data: String,
}

#[derive(serde::Deserialize)]
struct RawRecord<'a> {
    #[serde(default)]
    kind: Cow<'a, str>,
    #[serde(borrow, default)]
    payload: Option<&'a RawValue>,
}

fn serialization(err: serde_json::Error) -> KernelError {
    KernelError::Serialization(err.to_string())
}

fn write_event(
    bytes: &mut Vec<u8>,
    row: LogRow,
    session_id: &str,
    quoted_session_id: &[u8],
) -> Result<(), KernelError> {
    if let Ok(record) = serde_json::from_str::<RawRecord<'_>>(&row.data) {
        let _ = write!(bytes, r#"{{"seq":{},"session_id":"#, row.seq);
        bytes.extend_from_slice(quoted_session_id);
        bytes.extend_from_slice(br#","kind":"#);
        serde_json::to_writer(&mut *bytes, record.kind.as_ref()).map_err(serialization)?;
        bytes.extend_from_slice(br#","payload":"#);
        bytes.extend_from_slice(record.payload.map_or(b"null", |raw| raw.get().as_bytes()));
        bytes.push(b'}');
        return Ok(());
    }
    let mut record: Value = serde_json::from_str(&row.data).map_err(serialization)?;
    let event = SessionEvent {
        seq: row.seq,
        session_id: session_id.to_owned(),
        kind: record["kind"].as_str().unwrap_or_default().to_owned(),
        payload: record
            .get_mut("payload")
            .map(Value::take)
            .unwrap_or_default(),
    };
    serde_json::to_writer(bytes, &event).map_err(serialization)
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
    quoted_session_id: Vec<u8>,
    rows: I,
    count: usize,
    emitted_bytes: usize,
    has_more: bool,
    done: bool,
}

impl<S: FastSql, I: Iterator<Item = Result<LogRow, KernelError>>> EventPage<S, I> {
    fn new(sql: S, poll: EventPoll, rows: I) -> Result<Self, KernelError> {
        let quoted_session_id = serde_json::to_vec(poll.id()).map_err(serialization)?;
        Ok(Self {
            sql,
            poll,
            quoted_session_id,
            rows,
            count: 0,
            emitted_bytes: 0,
            has_more: false,
            done: false,
        })
    }

    fn reached_cap(&self) -> bool {
        self.poll
            .effective_limit()
            .is_some_and(|limit| self.count >= limit)
            || (self.count > 0 && self.emitted_bytes >= self.poll.byte_budget())
    }

    fn chunk(&mut self) -> Result<Vec<u8>, KernelError> {
        let mut bytes = Vec::with_capacity(CHUNK_BYTES + 1024);
        if self.count == 0 {
            bytes.extend_from_slice(br#"{"events":["#);
        }
        while let Some(row) = self.rows.next() {
            if self.reached_cap() {
                self.has_more = true;
                break;
            }
            if self.count > 0 {
                bytes.push(b',');
            }
            let before = bytes.len();
            write_event(&mut bytes, row?, self.poll.id(), &self.quoted_session_id)?;
            self.emitted_bytes = self.emitted_bytes.saturating_add(bytes.len() - before);
            self.count += 1;
            if bytes.len() >= CHUNK_BYTES {
                return Ok(bytes);
            }
        }
        self.finish(&mut bytes)?;
        Ok(bytes)
    }

    fn finish(&mut self, bytes: &mut Vec<u8>) -> Result<(), KernelError> {
        bytes.push(b']');
        if self.has_more {
            bytes.extend_from_slice(br#","has_more":true"#);
        }
        let full = self
            .poll
            .effective_limit()
            .is_some_and(|limit| self.count >= limit);
        if self.poll.may_have_children && !self.has_more && !full {
            let children = children(&self.sql)?;
            if !children.is_empty() {
                bytes.extend_from_slice(br#","children":"#);
                serde_json::to_writer(&mut *bytes, &children).map_err(serialization)?;
            }
        }
        bytes.push(b'}');
        self.done = true;
        Ok(())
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
    if let Some(before_seq) = poll.before_seq {
        return response_before(sql, poll, before_seq);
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
    EventPage::new(sql, poll, rows)?.into_response()
}

#[cfg(target_arch = "wasm32")]
fn response_before(
    sql: worker::SqlStorage,
    poll: EventPoll,
    before_seq: u64,
) -> Result<worker::Response, KernelError> {
    use super::worker_failure;

    let limit = poll.effective_limit().unwrap_or(256);
    let cursor = sql
        .exec(
            READ_LOGS_BEFORE,
            vec![
                format!("session:{}", poll.id()).into(),
                (poll.after_seq as i64).into(),
                (before_seq as i64).into(),
                (limit.saturating_add(1) as i64).into(),
            ],
        )
        .map_err(worker_failure)?;
    let rows = cursor
        .next::<LogRow>()
        .map(|row| row.map_err(worker_failure));
    let body = build_before_page(&sql, &poll, rows)?;
    let mut response = worker::Response::from_bytes(body).map_err(worker_failure)?;
    response
        .headers_mut()
        .set("content-type", "application/json")
        .map_err(worker_failure)?;
    Ok(response)
}

#[cfg_attr(not(any(test, target_arch = "wasm32")), allow(dead_code))]
fn build_before_page<S: FastSql, I: Iterator<Item = Result<LogRow, KernelError>>>(
    sql: &S,
    poll: &EventPoll,
    rows: I,
) -> Result<Vec<u8>, KernelError> {
    let max_count = poll.effective_limit().unwrap_or(256);
    let budget = poll.byte_budget();
    let mut collected = Vec::new();
    let mut total_bytes = 0usize;
    let mut has_more = false;
    for row in rows {
        let row = row?;
        let approx = row.data.len().saturating_add(96);
        if collected.len() >= max_count
            || (!collected.is_empty() && total_bytes.saturating_add(approx) > budget)
        {
            has_more = true;
            break;
        }
        total_bytes = total_bytes.saturating_add(approx);
        collected.push(row);
    }
    collected.reverse();
    let quoted_session_id = serde_json::to_vec(poll.id()).map_err(serialization)?;
    let mut bytes = Vec::with_capacity(total_bytes.saturating_add(256));
    bytes.extend_from_slice(br#"{"events":["#);
    for (idx, row) in collected.into_iter().enumerate() {
        if idx > 0 {
            bytes.push(b',');
        }
        write_event(&mut bytes, row, poll.id(), &quoted_session_id)?;
    }
    bytes.push(b']');
    if has_more {
        bytes.extend_from_slice(br#","has_more":true"#);
    } else if poll.may_have_children {
        let children = children(sql)?;
        if !children.is_empty() {
            bytes.extend_from_slice(br#","children":"#);
            serde_json::to_writer(&mut bytes, &children).map_err(serialization)?;
        }
    }
    bytes.push(b'}');
    Ok(bytes)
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
