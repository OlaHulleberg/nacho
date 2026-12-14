use super::{Db, Result, STORAGE, threads::Thread};
use nacho_contracts::session::SessionMeta;
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
pub(super) struct Update {
    pub thread: Thread,
    pub body: String,
    pub has_meta: bool,
}

impl Db {
    fn recent(&self, id: &str) -> Result<(i64, String)> {
        let stream = format!("session:{id}");
        let seq = self
            .rows(
                "SELECT coalesce(max(seq),0) AS seq FROM logs WHERE stream=?",
                vec![stream.as_str().into()],
            )?
            .pop()
            .and_then(|v| v["seq"].as_i64())
            .ok_or(STORAGE)?;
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
        })
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) async fn publish(env: worker::Env, sql: worker::SqlStorage, id: String, deleted: bool) {
    let Ok(update) = Db(sql).snapshot(&id, deleted, super::edge::now()) else {
        return;
    };
    let body = serde_json::json!(update);
    let send = super::edge::internal(&env, "/internal/threads/upsert", None, &body);
    let _ = crate::deadline::within(5000, send).await;
}
