use super::{Db, Result, STORAGE, threads::Thread};
use nacho_contracts::session::SessionMeta;
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
pub(super) struct Update {
    pub thread: Thread,
    pub body: String,
    pub has_meta: bool,
    pub running: Option<bool>,
}

impl Db {
    fn last_seq(&self, id: &str) -> Result<i64> {
        let stream = format!("session:{id}");
        self.rows(
            "SELECT coalesce(max(seq),0) AS seq FROM logs WHERE stream=?",
            vec![stream.as_str().into()],
        )?
        .pop()
        .and_then(|v| v["seq"].as_i64())
        .ok_or(STORAGE)
    }

    fn recent(&self, id: &str) -> Result<(i64, String)> {
        let stream = format!("session:{id}");
        let seq = self.last_seq(id)?;
        let rows = self.rows(
            "SELECT substr(json_extract(data,'$.payload.content'),1,4096) AS text
            FROM (SELECT data FROM logs WHERE stream=? ORDER BY seq DESC LIMIT 128)
            WHERE json_extract(data,'$.kind') IN ('user_message','assistant_message')
            AND json_type(data,'$.payload.content')='text' LIMIT 8",
            vec![stream.into()],
        )?;
        let mut body = rows
            .iter()
            .filter_map(|v| v["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n");
        body.truncate(body.floor_char_boundary(4096));
        Ok((seq, body))
    }

    pub fn snapshot(&self, id: &str, deleted: bool, now: i64) -> Result<Update> {
        let row = self
            .rows(
                "SELECT value FROM kv WHERE namespace='sessions' AND key=?",
                vec![id.into()],
            )?
            .pop();
        let meta: Option<SessionMeta> = row
            .as_ref()
            .and_then(|v| v["value"].as_str())
            .and_then(|s| serde_json::from_str(s).ok());
        let (last_seq, body) = if deleted {
            (0, String::new())
        } else {
            self.recent(id)?
        };
        let title = meta.as_ref().map(|m| m.title.as_str()).unwrap_or_default();
        let title = title[..title.floor_char_boundary(4096)].to_owned();
        let thread = Thread {
            session_id: id.to_owned(),
            title,
            deleted,
            last_seq,
            title_source: meta.as_ref().map(|m| m.title_source).unwrap_or_default(),
            kind: meta.as_ref().map(|m| m.kind).unwrap_or_default(),
            parent_session_id: meta.as_ref().and_then(|m| m.parent_session_id.clone()),
            forked_from_seq: meta
                .as_ref()
                .and_then(|m| m.forked_from_seq.map(|n| n as i64)),
            archived: meta.as_ref().is_some_and(|m| m.archived),
            runtime_id: "cloudflare".into(),
            project_id: None,
            model_json: None,
            created_at_ms: now,
            updated_at_ms: now,
        };
        Ok(Update {
            thread,
            body,
            has_meta: meta.is_some(),
            running: None,
        })
    }
}

#[derive(Default)]
pub(crate) struct Publication {
    pub deleted: bool,
    pub running: Option<bool>,
    pub fallback_title: Option<String>,
}

impl Update {
    pub fn prepare(&mut self, publication: Publication) {
        self.running = publication.running;
        if self.thread.title.trim().is_empty()
            && !publication.deleted
            && let Some(title) = publication.fallback_title
        {
            self.thread.title = title;
            self.thread.title_source = nacho_contracts::session::TitleSource::Seed;
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn root_seq(
    sql: worker::SqlStorage,
    id: &str,
) -> std::result::Result<u64, nacho_kernel::KernelError> {
    Db(sql)
        .last_seq(id)
        .ok()
        .and_then(|seq| seq.try_into().ok())
        .ok_or_else(|| nacho_kernel::KernelError::plugin("worker", "cannot read session sequence"))
}

#[cfg(target_arch = "wasm32")]
pub(crate) async fn heartbeat(env: &worker::Env, id: &str) {
    let body = serde_json::json!({"session_id": id});
    let send = super::edge::internal(env, "/internal/threads/heartbeat", None, &body);
    let _ = crate::deadline::within(5000, send).await;
}

#[cfg(target_arch = "wasm32")]
pub(crate) async fn notify_pool_changed(env: &worker::Env) {
    let body = serde_json::json!({});
    let send = super::edge::internal(env, "/internal/pool/notify", None, &body);
    let _ = crate::deadline::within(2000, send).await;
}

#[cfg(target_arch = "wasm32")]
pub(crate) async fn publish(
    env: worker::Env,
    sql: worker::SqlStorage,
    id: String,
    publication: Publication,
) {
    let Ok(mut update) = Db(sql).snapshot(&id, publication.deleted, super::edge::now()) else {
        return;
    };
    let timeout = if publication.running == Some(true) {
        500
    } else {
        5000
    };
    update.prepare(publication);
    let body = serde_json::json!(update);
    let send = super::edge::internal(&env, "/internal/threads/upsert", None, &body);
    let _ = crate::deadline::within(timeout, send).await;
}
