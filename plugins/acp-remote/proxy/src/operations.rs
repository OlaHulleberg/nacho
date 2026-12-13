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
    #[serde(flatten)]
    pub request: AcpProxyTurnReq,
}

type Waiter = watch::Receiver<Option<Value>>;

#[derive(Clone, Default)]
pub(crate) struct Operations(Arc<Mutex<Option<Journal>>>);

pub(crate) enum Entry {
    New(watch::Sender<Option<Value>>),
    Running(Waiter),
    Terminal(Value),
}

struct Journal {
    db: Connection,
    running: HashMap<String, Waiter>,
    _lock: std::fs::File,
}

fn interrupted() -> Value {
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
                return Ok(Entry::Terminal(
                    serde_json::from_str(&raw).map_err(unavailable)?,
                ));
            }
            return Ok(self
                .running
                .get(&id)
                .cloned()
                .map(Entry::Running)
                .unwrap_or_else(|| Entry::Terminal(interrupted())));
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
        let (tx, rx) = watch::channel(None);
        self.running.insert(id, rx);
        Ok(Entry::New(tx))
    }
}

fn unavailable(error: impl std::fmt::Display) -> StatusCode {
    eprintln!("Operation journal unavailable: {error}");
    StatusCode::SERVICE_UNAVAILABLE
}

impl Operations {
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

    pub async fn finish(&self, id: String, frame: Value) -> Value {
        self.with_journal(move |journal| journal.finish(&id, frame))
            .await
            .unwrap_or_else(|_| interrupted())
    }
}

pub(crate) fn replay(entry: Entry) -> Response {
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let frame = match entry {
            Entry::Running(mut receiver) => {
                tokio::select! {
                    _ = tx.closed() => return,
                    _ = receiver.changed() => receiver.borrow().clone().unwrap_or_else(interrupted),
                }
            }
            Entry::Terminal(frame) => frame,
            Entry::New(_) => return,
        };
        let _ = tx.send(frame);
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
        Ok(Entry::Terminal(frame)) => {
            Json(json!({"operation_id":id,"phase":"terminal","receipt":frame})).into_response()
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
        Ok(entry) => replay(entry),
        Err(code) => code.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn turn_holds_command_through_receipt_and_final_frame()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::tests::{safety::update, sample_req};
        use nacho_contracts::acp_remote::AcpProtocol;

        let dir = std::env::temp_dir().join(crate::state::random_hex_secret()?);
        let state = ProxyState::try_new(None, 300, false)?;
        *state.operations.0.lock().map_err(|_| "journal")? = Some(Journal::open_dir(&dir)?);
        let request = sample_req(
            "missing-test-cli",
            AcpProtocol::CliJsonStream,
            Default::default(),
        );
        let id = "turn".to_owned();
        let submission = Submission {
            operation_id: Some(id.clone()),
            request,
        };
        let response =
            crate::run_turn_stream(State(state.clone()), HeaderMap::new(), Json(submission)).await;
        assert_eq!(response.status(), 200);
        let sessions = state.sessions.lock().await;
        let (release, wait) = std::sync::mpsc::channel();
        let (ready, entered) = tokio::sync::oneshot::channel();
        let operations = state.operations.clone();
        let blocker = tokio::task::spawn_blocking(move || {
            let _journal = operations.0.lock();
            let _ = ready.send(());
            let _ = wait.recv_timeout(std::time::Duration::from_secs(10));
        });
        entered.await?;
        drop(sessions);
        tokio::task::yield_now().await;
        assert_eq!(update(&state, "missing-test-cli").await, 409);
        assert_eq!(update(&state, "true").await, 200);
        release.send(())?;
        blocker.await?;
        let bytes = axum::body::to_bytes(response.into_body(), 4096).await?;
        let Ok(Entry::Terminal(frame)) = state.operations.access(id, None).await else {
            return Err("missing terminal receipt".into());
        };
        assert!(std::str::from_utf8(&bytes)?.contains(&frame.to_string()));
        assert_eq!(update(&state, "missing-test-cli").await, 200);
        drop(state);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    fn submit(journal: &mut Journal, key: &str) -> Result<Entry, StatusCode> {
        journal.access(key.to_owned(), Some("session".into()))
    }

    #[test]
    fn abandoned_and_evicted_ids_cannot_dispatch_again() -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(crate::state::random_hex_secret()?);
        let mut journal = Journal::open_dir(&dir)?;
        assert!(matches!(submit(&mut journal, "lost"), Ok(Entry::New(_))));
        assert!(matches!(submit(&mut journal,"lost"),Ok(Entry::Terminal(v)) if v==interrupted()));
        assert!(matches!(
            journal.access("lost".into(), Some("different".into())),
            Err(StatusCode::CONFLICT)
        ));
        check_eviction(&mut journal);
        drop(journal);
        let mut restarted = Journal::open_dir(&dir)?;
        assert!(
            matches!(submit(&mut restarted,"running"),Ok(Entry::Terminal(v)) if v==interrupted())
        );
        check_oversize(&mut restarted);
        drop(restarted);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    fn check_oversize(restarted: &mut Journal) {
        let claim = submit(restarted, "large");
        assert!(matches!(claim, Ok(Entry::New(_))));
        let result = restarted.finish("large", json!({"answer":"a".repeat(MAX_BYTES)}));
        assert!(matches!(result,Ok(v) if v["type"]=="error"));
    }

    fn check_eviction(journal: &mut Journal) {
        let running = submit(journal, "running");
        assert!(matches!(running, Ok(Entry::New(_))));
        for n in 0..MAX_RECEIPTS {
            let key = n.to_string();
            let claim = submit(journal, &key);
            assert!(matches!(claim, Ok(Entry::New(_))));
            let frame = json!({"type":"done","answer":key});
            assert_eq!(journal.finish(&key, frame.clone()), Ok(frame));
        }
        assert!(matches!(submit(journal, "lost"), Err(StatusCode::GONE)));
        assert!(matches!(submit(journal, "running"), Ok(Entry::Running(_))));
    }
}
