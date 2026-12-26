use nacho_contracts::agent::{FollowUpItem, FollowUpListRes};
use nacho_durable_loop::followups::StoredState;
use nacho_kernel::KernelError;
use serde_json::Value;
use std::collections::BTreeMap;

type Result<T> = std::result::Result<T, KernelError>;

trait Database {
    fn exec(&self, query: &str, args: &[&str]) -> Result<Vec<String>>;
}

const SCHEMA: [&str; 5] = [
    "CREATE TABLE IF NOT EXISTS followup_sessions(session_id TEXT PRIMARY KEY,paused INTEGER,next_id INTEGER,next_position INTEGER,rev INTEGER,updated_at_ms INTEGER)",
    "CREATE TABLE IF NOT EXISTS followup_items(session_id TEXT,id TEXT,position INTEGER,mode TEXT,delivery TEXT,preview TEXT,created_at_ms INTEGER,overrides_json TEXT,in_flight_turn INTEGER,declined_turn INTEGER,PRIMARY KEY(session_id,id))",
    "CREATE INDEX IF NOT EXISTS followup_order ON followup_items(session_id,position)",
    "CREATE TABLE IF NOT EXISTS followup_bodies(session_id TEXT,id TEXT,content TEXT,image_refs_json TEXT,audio_refs_json TEXT,attachments_json TEXT,PRIMARY KEY(session_id,id))",
    "CREATE TABLE IF NOT EXISTS followup_delivered(session_id TEXT,turn_id INTEGER,id TEXT,body_json TEXT,PRIMARY KEY(session_id,turn_id,id))",
];

const ITEMS: &str = "SELECT json_object('id',id,'position',position,'mode',json(mode),'delivery',json(delivery),'content',content,
'images',json(image_refs_json),'audio',json(audio_refs_json),'attachments',json(attachments_json),
'flight',in_flight_turn,'declined',declined_turn,'released',json_extract(overrides_json,'$.released')) AS data
FROM followup_items JOIN followup_bodies USING(session_id,id) WHERE session_id=? ORDER BY position";

fn error(e: impl ToString) -> KernelError {
    KernelError::plugin("followups", e.to_string())
}
fn encode(v: impl serde::Serialize) -> Result<String> {
    serde_json::to_string(&v).map_err(error)
}
fn decode<T: serde::de::DeserializeOwned>(raw: &str) -> Result<T> {
    serde_json::from_str(raw).map_err(error)
}

#[derive(Default)]
struct Entry {
    state: StoredState,
    positions: BTreeMap<String, i64>,
    next: i64,
}

impl Entry {
    fn hydrate(db: &impl Database, sid: &str) -> Result<Self> {
        let rows = db.exec(
 "SELECT json_object('paused',json(iif(paused,'true','false')),'next_id',next_id,'rev',rev,'next',next_position) AS data FROM followup_sessions WHERE session_id=?",
 &[sid],
 )?;
        let Some(head) = rows.first() else {
            let legacy = db.exec(
                "SELECT value AS data FROM kv WHERE namespace='loop_followups' AND key=?",
                &[sid],
            )?;
            let mut state: StoredState = legacy
                .first()
                .map(|v| decode(v))
                .transpose()?
                .unwrap_or_default();
            state.paused &= !state.items.is_empty();
            return Self::default().write(db, sid, state);
        };
        let mut entry = Self {
            state: decode(head)?,
            next: decode::<Value>(head)?["next"].as_i64().unwrap_or_default(),
            ..Self::default()
        };
        for raw in db.exec(ITEMS, &[sid])? {
            let row: Value = decode(&raw)?;
            let item: FollowUpItem = decode(&raw)?;
            entry.positions.insert(
                item.id.clone(),
                row["position"].as_i64().unwrap_or_default(),
            );
            for (key, map) in [
                ("flight", &mut entry.state.in_flight),
                ("declined", &mut entry.state.declined),
                ("released", &mut entry.state.released),
            ] {
                if let Some(turn) = row[key].as_u64() {
                    map.insert(item.id.clone(), turn);
                }
            }
            entry.state.items.push(item);
        }
        let delivered = db.exec(
 "SELECT json_array(turn_id,json(body_json)) AS data FROM followup_delivered WHERE session_id=? ORDER BY rowid",
 &[sid],
 )?;
        for raw in delivered {
            entry.state.recorded.push(decode(&raw)?);
        }
        Ok(entry)
    }

    fn write(&self, db: &impl Database, sid: &str, state: StoredState) -> Result<Self> {
        let (positions, next) = self.write_items(db, sid, &state)?;
        for id in self
            .positions
            .keys()
            .filter(|id| !positions.contains_key(*id))
        {
            db.exec(
                "DELETE FROM followup_items WHERE session_id=? AND id=?",
                &[sid, id],
            )?;
            db.exec(
                "DELETE FROM followup_bodies WHERE session_id=? AND id=?",
                &[sid, id],
            )?;
        }
        self.delivered(db, sid, &state)?;
        db.exec(
            "INSERT OR REPLACE INTO followup_sessions VALUES(?,?,?,?,?,unixepoch('subsec')*1000)",
            &[
                sid,
                if state.paused { "1" } else { "0" },
                &state.next_id.to_string(),
                &next.to_string(),
                &state.rev.to_string(),
            ],
        )?;
        Ok(Self {
            state,
            positions,
            next,
        })
    }

    fn write_items(
        &self,
        db: &impl Database,
        sid: &str,
        state: &StoredState,
    ) -> Result<(BTreeMap<String, i64>, i64)> {
        let mut next = self.next;
        let mut positions = BTreeMap::new();
        let mut last = None;
        let old: BTreeMap<_, _> = self.state.items.iter().map(|i| (&i.id, i)).collect();
        for item in &state.items {
            let id = &item.id;
            let prior = self.positions.get(id).copied();
            let pos = match (last, prior) {
                (None, _)
                    if self.state.items.first().is_some_and(|it| {
                        it.id != *id && state.items.iter().any(|i| i.id == it.id)
                    }) =>
                {
                    self.positions.values().min().copied().unwrap_or(0) - 1
                }
                (None, Some(p)) => p,
                (Some(prev), Some(p)) if p > prev => p,
                _ => {
                    next += 1;
                    next
                }
            };
            last = Some(pos);
            positions.insert(id.clone(), pos);
            let before = old.get(id);
            if before.is_none_or(|it| {
                it.content != item.content
                    || it.images != item.images
                    || it.audio != item.audio
                    || it.attachments != item.attachments
            }) {
                db.exec(
                    "INSERT OR REPLACE INTO followup_bodies VALUES(?,?,?,?,?,?)",
                    &[
                        sid,
                        id,
                        &item.content,
                        &encode(&item.images)?,
                        &encode(&item.audio)?,
                        &encode(&item.attachments)?,
                    ],
                )?;
            }
            if prior != Some(pos)
                || before.is_none_or(|it| *it != item)
                || self.state.in_flight.get(id) != state.in_flight.get(id)
                || self.state.declined.get(id) != state.declined.get(id)
                || self.state.released.get(id) != state.released.get(id)
            {
                write_meta(db, sid, item, pos, state)?;
            }
        }
        Ok((positions, next))
    }

    fn delivered(&self, db: &impl Database, sid: &str, state: &StoredState) -> Result<()> {
        for (turn, item) in &self.state.recorded {
            if !state
                .recorded
                .iter()
                .any(|(t, i)| t == turn && i.id == item.id)
            {
                db.exec(
                    "DELETE FROM followup_delivered WHERE session_id=? AND turn_id=? AND id=?",
                    &[sid, &turn.to_string(), &item.id],
                )?;
            }
        }
        for pair in &state.recorded {
            if !self.state.recorded.contains(pair) {
                db.exec(
                    "INSERT OR REPLACE INTO followup_delivered VALUES(?,?,?,?)",
                    &[sid, &pair.0.to_string(), &pair.1.id, &encode(&pair.1)?],
                )?;
            }
        }
        Ok(())
    }
}

fn write_meta(
    db: &impl Database,
    sid: &str,
    item: &FollowUpItem,
    pos: i64,
    state: &StoredState,
) -> Result<()> {
    let id = &item.id;
    let query = "INSERT INTO followup_items VALUES(?,?,?,?,?,?,unixepoch('subsec')*1000,?,nullif(?,''),nullif(?,''))
        ON CONFLICT(session_id,id) DO UPDATE SET position=excluded.position,mode=excluded.mode,
        delivery=excluded.delivery,preview=excluded.preview,overrides_json=excluded.overrides_json,
        in_flight_turn=excluded.in_flight_turn,declined_turn=excluded.declined_turn";
    db.exec(
        query,
        &[
            sid,
            id,
            &pos.to_string(),
            &encode(item.mode)?,
            &encode(item.delivery)?,
            &item.content.chars().take(96).collect::<String>(),
            &encode(serde_json::json!({"released":state.released.get(id)}))?,
            &state
                .in_flight
                .get(id)
                .map(u64::to_string)
                .unwrap_or_default(),
            &state
                .declined
                .get(id)
                .map(u64::to_string)
                .unwrap_or_default(),
        ],
    )?;
    Ok(())
}

struct FollowupQueue<D> {
    db: D,
    hot: BTreeMap<String, Entry>,
}

impl<D: Database> FollowupQueue<D> {
    fn new(db: D) -> Result<Self> {
        for query in SCHEMA {
            db.exec(query, &[])?;
        }
        Ok(Self {
            db,
            hot: BTreeMap::new(),
        })
    }
    fn state(&mut self, sid: &str) -> Result<&StoredState> {
        if !self.hot.contains_key(sid) {
            self.hot.insert(sid.into(), Entry::hydrate(&self.db, sid)?);
        }
        Ok(&self.hot[sid].state)
    }
    fn save(&mut self, sid: &str, state: StoredState) -> Result<FollowUpListRes> {
        let entry = self
            .hot
            .get(sid)
            .ok_or_else(|| error("Missing queue"))?
            .write(&self.db, sid, state)?;
        let list = list(sid, &entry.state);
        self.hot.insert(sid.into(), entry);
        Ok(list)
    }
}
fn list(sid: &str, s: &StoredState) -> FollowUpListRes {
    FollowUpListRes {
        session_id: sid.into(),
        paused: s.paused,
        items: s.items.clone(),
        rev: s.rev,
    }
}

#[cfg(target_arch = "wasm32")]
mod durable;
#[cfg(target_arch = "wasm32")]
pub(super) use durable::DoFollowUpStore;
#[cfg(test)]
mod tests;
