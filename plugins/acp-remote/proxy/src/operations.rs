use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use nacho_contracts::acp_remote::AcpProxyTurnReq;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use crate::state::ProxyState;

const MAX_ACTIVE: usize = 64;
const MAX_RECEIPTS: i64 = 256;
const MAX_IDENTITIES: i64 = 16_384;
const MAX_BYTES: usize = 1024 * 1024;

#[derive(Deserialize)]
pub(crate) struct Submission {
    pub operation_id: Option<String>,
    #[serde(default)]
    pub replay_events: bool,
    #[serde(flatten)]
    pub request: AcpProxyTurnReq,
}

use crate::replay::{History, Reader, Sender};

#[derive(Clone, Default)]
pub(crate) struct Operations(Arc<Mutex<Option<Journal>>>);

pub(crate) enum Entry {
    New(Sender),
    Running(Reader),
    Terminal(Value, Vec<Value>),
}

struct Journal {
    db: Connection,
    running: HashMap<String, Reader>,
    _lock: std::fs::File,
}

pub(crate) fn interrupted() -> Value {
    json!({"type":"error","message":"Proxy operation interrupted"})
}

fn valid(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

impl Journal {
    fn open() -> Result<Self, Box<dyn std::error::Error>> {
        let dir = std::env::var_os("NACHO_ACP_STATE_DIR")
            .map(PathBuf::from)
            .or_else(|| std::env::home_dir().map(|p| p.join(".nacho/acp-proxy")))
            .ok_or("No proxy state directory")?;
        Self::open_dir(&dir)
    }

    fn open_dir(dir: &std::path::Path) -> Result<Self, Box<dyn std::error::Error>> {
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.recursive(true).create(dir)?;
        let lock = std::fs::File::options()
            .create(true)
            .append(true)
            .open(dir.join("operations.lock"))?;
        lock.try_lock()?;
        let db = Connection::open(dir.join("operations.sqlite"))?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS operations (
            id TEXT PRIMARY KEY, identity TEXT NOT NULL, terminal TEXT, updated INTEGER NOT NULL
        );
        PRAGMA foreign_keys = ON;
        CREATE TABLE IF NOT EXISTS operation_frames (
            id TEXT PRIMARY KEY REFERENCES operations(id) ON DELETE CASCADE, frames TEXT NOT NULL
        )",
        )?;
        db.execute(
            "UPDATE operations SET terminal=? WHERE terminal IS NULL",
            [interrupted().to_string()],
        )?;
        Ok(Self {
            db,
            running: HashMap::new(),
            _lock: lock,
        })
    }

    fn reap(&mut self) -> Result<(), StatusCode> {
        let abandoned: Vec<_> = self
            .running
            .iter()
            .filter(|(_, rx)| rx.has_changed().is_err())
            .map(|(id, _)| id.clone())
            .collect();
        for id in abandoned {
            self.finish(&id, interrupted())?;
        }
        Ok(())
    }

    fn finish(&mut self, id: &str, frame: Value) -> Result<Value, StatusCode> {
        let raw = frame.to_string();
        let (frame, raw) = if raw.len() > MAX_BYTES {
            let error = json!({"type":"error","message":"Proxy receipt too large"});
            let encoded = error.to_string();
            (error, encoded)
        } else {
            (frame, raw)
        };
        let tx = self.db.transaction().map_err(unavailable)?;
        if let Some(rx) = self.running.get(id) {
            save_frames(&tx, id, &rx.borrow().frames())?;
        }
        let changed = tx.execute(
            "UPDATE operations SET terminal=?, updated=unixepoch() WHERE id=? AND terminal IS NULL",
            params![raw,id],
        ).map_err(unavailable)?;
        if changed != 1 {
            return Err(StatusCode::CONFLICT);
        }
        tx.execute(
            "UPDATE operations SET terminal='' WHERE id IN (
                SELECT id FROM operations WHERE terminal <> '' AND id <> ?
                ORDER BY updated DESC, rowid DESC LIMIT -1 OFFSET ?)",
            params![id, MAX_RECEIPTS - 1],
        )
        .map_err(unavailable)?;
        tx.execute("DELETE FROM operation_frames WHERE id IN (SELECT id FROM operations WHERE terminal='')",[])
            .map_err(unavailable)?;
        tx.commit().map_err(unavailable)?;
        self.running.remove(id);
        Ok(frame)
    }

    fn access(&mut self, id: String, identity: Option<String>) -> Result<Entry, StatusCode> {
        self.reap()?;
        let existing = self
            .db
            .query_row(
                "SELECT identity, terminal FROM operations WHERE id=?",
                [&id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
            )
            .optional()
            .map_err(unavailable)?;
        if let Some((stored, frame)) = existing {
            if identity.is_some_and(|key| stored != key) {
                return Err(StatusCode::CONFLICT);
            }
            if let Some(raw) = frame {
                if raw.is_empty() {
                    return Err(StatusCode::GONE);
                }
                let frames = load_frames(&self.db, &id)?;
                let frame = serde_json::from_str(&raw).map_err(unavailable)?;
                return Ok(Entry::Terminal(
                    crate::replay::restore(frame, &frames),
                    frames,
                ));
            }
            return Ok(self
                .running
                .get(&id)
                .cloned()
                .map(Entry::Running)
                .unwrap_or_else(|| Entry::Terminal(interrupted(), vec![])));
        }
        let key = identity.ok_or(StatusCode::NOT_FOUND)?;
        if self.running.len() >= MAX_ACTIVE {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        self.db
            .execute(
                "DELETE FROM operations WHERE terminal IS NOT NULL AND updated < unixepoch()-86400",
                [],
            )
            .map_err(unavailable)?;
        let inserted = self
            .db
            .execute(
                "INSERT INTO operations SELECT ?, ?, NULL, unixepoch()
             WHERE (SELECT COUNT(*) FROM operations) < ?",
                params![id, key, MAX_IDENTITIES],
            )
            .map_err(unavailable)?;
        if inserted == 0 {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        let (tx, rx) = watch::channel(History::default());
        self.running.insert(id, rx);
        Ok(Entry::New(tx))
    }
}

fn save_frames(db: &Connection, id: &str, frames: &[Value]) -> Result<(), StatusCode> {
    let json = serde_json::to_string(frames).map_err(unavailable)?;
    db.execute(
        "INSERT OR REPLACE INTO operation_frames (id,frames) VALUES (?,?)",
        params![id, json],
    )
    .map_err(unavailable)?;
    Ok(())
}

fn load_frames(db: &Connection, id: &str) -> Result<Vec<Value>, StatusCode> {
    let raw: Option<String> = db
        .query_row(
            "SELECT frames FROM operation_frames WHERE id=?",
            [id],
            |row| row.get(0),
        )
        .optional()
        .map_err(unavailable)?;
    raw.map(|s| serde_json::from_str(&s).map_err(unavailable))
        .transpose()
        .map(Option::unwrap_or_default)
}

fn unavailable(error: impl std::fmt::Display) -> StatusCode {
    eprintln!("Operation journal unavailable: {error}");
    StatusCode::SERVICE_UNAVAILABLE
}

impl Operations {
    #[cfg(all(test, unix))]
    pub fn temporary(dir: &std::path::Path) -> Result<Self, Box<dyn std::error::Error>> {
        let journal = Journal::open_dir(dir)?;
        Ok(Self(Arc::new(Mutex::new(Some(journal)))))
    }

    async fn with_journal<T: Send + 'static>(
        &self,
        action: impl FnOnce(&mut Journal) -> Result<T, StatusCode> + Send + 'static,
    ) -> Result<T, StatusCode> {
        let store = self.0.clone();
        tokio::task::spawn_blocking(move || {
            let mut guard = store.lock().map_err(unavailable)?;
            if guard.is_none() {
                *guard = Some(Journal::open().map_err(unavailable)?);
            }
            action(guard.as_mut().ok_or(StatusCode::SERVICE_UNAVAILABLE)?)
        })
        .await
        .map_err(unavailable)?
    }

    pub async fn access(
        &self,
        id: String,
        request: Option<&AcpProxyTurnReq>,
    ) -> Result<Entry, StatusCode> {
        if !valid(&id) {
            return Err(StatusCode::BAD_REQUEST);
        }
        let identity = request.map(|r| json!([r.session_id, r.turn_id, r.harness.id]).to_string());
        if identity.as_ref().is_some_and(|key| key.len() > 4096) {
            return Err(StatusCode::BAD_REQUEST);
        }
        self.with_journal(move |journal| journal.access(id, identity))
            .await
    }

    pub async fn save(&self, id: String, frames: Vec<Value>) {
        let _ = self
            .with_journal(move |journal| save_frames(&journal.db, &id, &frames))
            .await;
    }

    pub async fn finish(&self, id: String, frame: Value) -> Value {
        self.with_journal(move |journal| journal.finish(&id, frame))
            .await
            .unwrap_or_else(|_| interrupted())
    }
}

pub(crate) fn replay(entry: Entry, include_events: bool) -> Response {
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        match entry {
            Entry::Running(receiver) => crate::replay::follow(receiver, tx, include_events).await,
            Entry::Terminal(frame, frames) => {
                if include_events {
                    for value in frames {
                        if tx.send(value).is_err() {
                            return;
                        }
                    }
                }
                let _ = tx.send(frame);
            }
            Entry::New(_) => {}
        }
    });
    crate::sse_response(rx)
}

pub(crate) async fn lookup(
    State(state): State<ProxyState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if !crate::is_authorized(&state, &headers) {
        return crate::unauthorized();
    }
    match state.operations.access(id.clone(), None).await {
        Ok(Entry::Running(_)) => Json(json!({"operation_id":id,"phase":"running"})).into_response(),
        Ok(Entry::Terminal(frame, frames)) => {
            Json(json!({"operation_id":id,"phase":"terminal","receipt":frame,"frames":frames}))
                .into_response()
        }
        Ok(Entry::New(_)) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        Err(code) => code.into_response(),
    }
}

pub(crate) async fn attach(
    State(state): State<ProxyState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if !crate::is_authorized(&state, &headers) {
        return crate::unauthorized();
    }
    match state.operations.access(id, None).await {
        Ok(entry) => replay(entry, true),
        Err(code) => code.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn journal_reconnects_live_and_replays_after_restart()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(crate::state::random_hex_secret()?);
        let mut journal = Journal::open_dir(&dir)?;
        let id = "op".to_owned();
        let Entry::New(tx) = journal
            .access(id.clone(), Some("key".into()))
            .map_err(|e| e.to_string())?
        else {
            return Err("new".into());
        };
        let segment = json!({"type":"assistant_segment","seq":1,"text":"before"});
        let receipt = json!({"type":"input_delivery","seq":2,"delivered":true});
        tx.send_modify(|h| h.push(segment.clone()));
        let Entry::Running(rx) = journal
            .access(id.clone(), None)
            .map_err(|e| e.to_string())?
        else {
            return Err("running".into());
        };
        let (writer, mut reader) = mpsc::unbounded_channel();
        let task = tokio::spawn(crate::replay::follow(rx, writer, true));
        assert_eq!(reader.recv().await, Some(segment.clone()));
        tx.send_modify(|h| h.push(receipt.clone()));
        let end = journal
            .finish(&id, json!({"type":"done","answer":"tail"}))
            .map_err(|e| e.to_string())?;
        tx.send_modify(|h| h.finish(end.clone()));
        task.await?;
        assert_eq!(reader.recv().await, Some(receipt.clone()));
        assert_eq!(reader.recv().await, Some(end.clone()));
        assert!(reader.recv().await.is_none());
        drop(journal);
        let mut journal = Journal::open_dir(&dir)?;
        let Entry::Terminal(frame, frames) = journal
            .access(id, Some("key".into()))
            .map_err(|e| e.to_string())?
        else {
            return Err("terminal".into());
        };
        assert_eq!(frame, end);
        assert_eq!(frames, vec![segment, receipt]);
        drop(journal);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }
}
