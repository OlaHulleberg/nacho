use super::{Db, INVALID, MAX_INT, Result, STORAGE, flag, sync::valid_json, valid_key};
use nacho_contracts::session::{SessionKind, TitleSource};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Deserialize, Serialize)]
pub(super) struct Thread {
    #[serde(default = "nacho_contracts::session::default_zone_id")]
    pub zone_id: String,
    pub session_id: String,
    pub title: String,
    pub title_source: TitleSource,
    #[serde(default)]
    pub kind: SessionKind,
    pub parent_session_id: Option<String>,
    pub forked_from_seq: Option<i64>,
    pub runtime_id: String,
    pub project_id: Option<String>,
    pub model_json: Option<String>,
    pub last_seq: i64,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub deleted: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

fn priority(source: TitleSource) -> u8 {
    match source {
        TitleSource::Seed => 0,
        TitleSource::Auto => 1,
        TitleSource::Manual => 2,
    }
}

impl Thread {
    pub fn valid(&self) -> bool {
        nacho_contracts::permissions::valid_zone_id(&self.zone_id)
            && valid_key(&self.session_id)
            && valid_key(&self.runtime_id)
            && self.title.len() <= 4096
            && !self.title.contains('\0')
            && self.parent_session_id.as_deref().is_none_or(valid_key)
            && self.project_id.as_deref().is_none_or(valid_key)
            && self.model_json.as_deref().is_none_or(valid_json)
            && [
                self.created_at_ms,
                self.updated_at_ms,
                self.last_seq,
                self.forked_from_seq.unwrap_or(0),
            ]
            .into_iter()
            .all(|n| (0..=MAX_INT).contains(&n))
    }

    fn merge(self, other: Self) -> Option<Self> {
        let (mut newer, older) = if self.updated_at_ms >= other.updated_at_ms {
            (self, other)
        } else {
            if self.last_seq <= other.last_seq
                && priority(self.title_source) <= priority(other.title_source)
            {
                return None;
            }
            (other, self)
        };
        if priority(older.title_source) > priority(newer.title_source) {
            newer.title_source = older.title_source;
            newer.title = older.title;
        }
        newer.last_seq = newer.last_seq.max(older.last_seq);
        Some(newer)
    }

    fn preserve_context(&mut self, old: &Self, has_meta: bool) {
        self.created_at_ms = old.created_at_ms;
        if self.deleted || old.project_id.is_some() {
            self.project_id.clone_from(&old.project_id);
        }
        if self.deleted || old.model_json.is_some() {
            self.model_json.clone_from(&old.model_json);
        }
        if self.deleted
            || self.title.trim().is_empty()
            || (!has_meta && !old.title.trim().is_empty())
        {
            self.title.clone_from(&old.title);
            self.title_source = old.title_source;
        }
        if self.deleted || !has_meta {
            self.kind = old.kind;
            self.parent_session_id.clone_from(&old.parent_session_id);
            self.forked_from_seq = old.forked_from_seq;
            self.archived = old.archived;
        }
    }
}

pub(super) struct UpsertOutcome {
    pub applied: bool,
    pub higher_head: Option<(i64, i64)>,
}

impl Db {
    fn write_thread(&self, t: &Thread, next_rev: Option<i64>) -> Result<()> {
        let rev = match next_rev {
            Some(rev) => rev,
            None => self.rev()? + 1,
        };
        let source = json!(t.title_source);
        let kind = json!(t.kind);
        self.rows(
            "INSERT INTO threads(zone_id,session_id,title,title_source,kind,parent_session_id,forked_from_seq,
            runtime_id,project_id,model_json,last_seq,archived,deleted,created_at_ms,updated_at_ms,rev)
            VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)
            ON CONFLICT(session_id) DO UPDATE SET title=excluded.title,title_source=excluded.title_source,
            kind=excluded.kind,parent_session_id=excluded.parent_session_id,forked_from_seq=excluded.forked_from_seq,
            runtime_id=excluded.runtime_id,project_id=excluded.project_id,model_json=excluded.model_json,
            last_seq=excluded.last_seq,archived=excluded.archived,deleted=excluded.deleted,
            created_at_ms=excluded.created_at_ms,updated_at_ms=excluded.updated_at_ms,rev=excluded.rev",
            vec![
                t.zone_id.as_str().into(),
                t.session_id.as_str().into(),
                t.title.as_str().into(),
                source.as_str().ok_or(STORAGE)?.into(),
                kind.as_str().ok_or(STORAGE)?.into(),
                t.parent_session_id.as_deref().into(),
                t.forked_from_seq.into(),
                t.runtime_id.as_str().into(),
                t.project_id.as_deref().into(),
                t.model_json.as_deref().into(),
                t.last_seq.into(),
                i64::from(t.archived).into(),
                i64::from(t.deleted).into(),
                t.created_at_ms.into(),
                t.updated_at_ms.into(),
                rev.into(),
            ],
        )?;
        if next_rev.is_none() {
            self.set_rev(rev)?;
        }
        Ok(())
    }

    pub fn upsert(&self, next: Thread, index: Option<(String, bool)>) -> Result<bool> {
        Ok(self.upsert_at(next, index, None)?.applied)
    }

    pub(super) fn upsert_at(
        &self,
        mut next: Thread,
        index: Option<(String, bool)>,
        next_rev: Option<i64>,
    ) -> Result<UpsertOutcome> {
        if !next.valid() {
            return Err(INVALID);
        }
        let incoming_seq = next.last_seq;
        let has_meta = index.as_ref().is_some_and(|(_, meta)| *meta);
        let mut body = index.map(|(body, _)| body);
        let mut refresh = true;
        if let Some(mut row) = self
            .rows(
                "SELECT * FROM threads WHERE session_id=?",
                vec![next.session_id.as_str().into()],
            )?
            .pop()
        {
            flag(&mut row, "archived");
            flag(&mut row, "deleted");
            let old: Thread = serde_json::from_value(row).map_err(|_| STORAGE)?;
            if next.deleted && body.is_none() {
                next.zone_id.clone_from(&old.zone_id);
            }
            if old.zone_id != next.zone_id {
                return Err(INVALID);
            }
            if body.is_some() {
                next.preserve_context(&old, has_meta);
                if next.last_seq < old.last_seq {
                    body = None;
                }
            }
            let previous = (old.title.clone(), old.deleted, old.updated_at_ms, old.last_seq);
            let Some(merged) = next.merge(old) else {
                let higher_head = (previous.3 > incoming_seq).then_some((previous.2, previous.3));
                return Ok(UpsertOutcome {
                    applied: false,
                    higher_head,
                });
            };
            next = merged;
            refresh = next.title != previous.0 || next.deleted != previous.1 || body.is_some();
        }
        let higher_head = (next.last_seq > incoming_seq).then_some((next.updated_at_ms, next.last_seq));
        self.write_thread(&next, next_rev)?;
        if next.deleted {
            let _ = self.delete_decision_root(&next.session_id);
        }
        if refresh {
            self.refresh_index(&next, body)?;
        }
        Ok(UpsertOutcome {
            applied: true,
            higher_head,
        })
    }

    fn refresh_index(&self, thread: &Thread, body: Option<String>) -> Result<()> {
        let id = thread.session_id.as_str();
        if thread.deleted {
            self.rows(
                "DELETE FROM thread_fts WHERE rowid=(SELECT rowid FROM threads WHERE session_id=?)",
                vec![id.into()],
            )?;
            return Ok(());
        }
        let body = match body {
            Some(s) => s,
            None => self.rows(
                "SELECT body FROM thread_fts WHERE rowid=(SELECT rowid FROM threads WHERE session_id=?)",
                vec![id.into()],
            )?.pop().and_then(|v| v["body"].as_str().map(str::to_owned)).unwrap_or_default(),
        };
        let body = &body[..body.floor_char_boundary(4096 - thread.title.len())];
        self.rows(
            "INSERT OR REPLACE INTO thread_fts(rowid,session_id,title,body)
            SELECT rowid,session_id,title,? FROM threads WHERE session_id=?",
            vec![body.into(), id.into()],
        )?;
        Ok(())
    }

    pub(super) fn routing(&self, id: &str) -> Result<Value> {
        let rows=self.rows("SELECT session_id,zone_id,parent_session_id,forked_from_seq,kind,title,runtime_id FROM threads WHERE session_id=? AND deleted=0",vec![id.into()])?;
        let mut row = rows.into_iter().next().unwrap_or(Value::Null);
        if row.is_object() {
            row["deleted"] = json!(false);
        }
        Ok(json!({"thread":row}))
    }

    pub fn get_thread(&self, session_id: &str, allowed_zones: Option<&[String]>) -> Result<Value> {
        if !valid_key(session_id) {
            return Err(INVALID);
        }
        let Some(mut row) = self
            .rows(
                "SELECT * FROM threads WHERE session_id=? AND deleted=0 AND (? OR zone_id IN (SELECT value FROM json_each(?)))",
                vec![session_id.into(),i32::from(allowed_zones.is_none()).into(),serde_json::json!(allowed_zones).to_string().into()],
            )?
            .pop()
        else {
            return Ok(json!({ "thread": Value::Null }));
        };
        flag(&mut row, "archived");
        flag(&mut row, "deleted");
        Ok(json!({ "thread": row }))
    }

    pub fn list_threads(
        &self,
        query: Option<&str>,
        limit: usize,
        include_subagents: bool,
        allowed_zones: Option<&[String]>,
    ) -> Result<Value> {
        let active: std::collections::BTreeSet<String> = self
            .active_sessions(super::edge::now(), allowed_zones)?
            .into_iter()
            .collect();
        let needle = query
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_lowercase);
        let max = limit.clamp(1, nacho_orchestration::limits::LIST_THREADS_MAX_LIMIT);
        let rows = self.rows(
            "SELECT * FROM threads WHERE deleted=0 AND (? OR zone_id IN (SELECT value FROM json_each(?))) ORDER BY updated_at_ms DESC",
            vec![i32::from(allowed_zones.is_none()).into(),serde_json::json!(allowed_zones).to_string().into()],
        )?;
        let mut threads = Vec::new();
        for mut row in rows {
            flag(&mut row, "archived");
            flag(&mut row, "deleted");
            let thread: Thread = serde_json::from_value(row).map_err(|_| STORAGE)?;
            if !include_subagents && thread.kind == SessionKind::Subagent {
                continue;
            }
            if let Some(ref query) = needle
                && !thread.title.to_lowercase().contains(query)
                && !thread.session_id.to_lowercase().contains(query)
            {
                continue;
            }
            let running = active.contains(&thread.session_id);
            threads.push(json!({
                "session": {
                    "id": thread.session_id, "zone_id":thread.zone_id,
                    "title": thread.title,
                    "title_source": thread.title_source,
                    "parent_session_id": thread.parent_session_id,
                    "forked_from_seq": thread.forked_from_seq.map(|n| n as u64),
                    "kind": thread.kind,
                    "archived": thread.archived,
                    "created_at_ms": thread.created_at_ms as u64,
                    "updated_at_ms": thread.updated_at_ms as u64,
                },
                "running": running,
            }));
            if threads.len() >= max {
                break;
            }
        }
        Ok(json!({ "threads": threads }))
    }

    pub fn search(&self, input: &str, allowed_zones: Option<&[String]>) -> Result<Value> {
        let query = input
            .split(|c: char| !c.is_alphanumeric())
            .filter(|s| !s.is_empty())
            .take(12)
            .map(|s| format!("\"{}\"", s.chars().take(64).collect::<String>()))
            .collect::<Vec<_>>()
            .join(" ");
        if query.is_empty() {
            return Ok(json!({"items":[]}));
        }
        let mut items = self.rows(
            "SELECT t.zone_id,t.session_id,t.title,snippet(thread_fts,-1,'','','…',24) AS snippet,
            t.updated_at_ms,t.archived,t.project_id FROM thread_fts JOIN threads t
            ON t.rowid=thread_fts.rowid AND t.session_id=thread_fts.session_id
            WHERE thread_fts MATCH ? AND t.deleted=0 AND (? OR t.zone_id IN (SELECT value FROM json_each(?))) ORDER BY rank,t.updated_at_ms DESC LIMIT 50",
            vec![query.into(),i32::from(allowed_zones.is_none()).into(),serde_json::json!(allowed_zones).to_string().into()],
        )?;
        for item in &mut items {
            flag(item, "archived");
        }
        Ok(json!({"items":items}))
    }
}
