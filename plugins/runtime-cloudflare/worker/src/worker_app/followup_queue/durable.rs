use super::*;
use crate::stream_cf::StreamHub;
use nacho_durable_loop::{HostError, followups::FollowUpStore};
use std::cell::RefCell;
use worker::{SqlStorage, send::SendWrapper};

impl Database for SqlStorage {
    fn exec(&self, query: &str, args: &[&str]) -> Result<Vec<String>> {
        #[derive(serde::Deserialize)]
        struct Row {
            data: String,
        }
        let cursor = self
            .exec(query, args.iter().map(|v| (*v).into()).collect::<Vec<_>>())
            .map_err(error)?;
        if !query.starts_with("SELECT") {
            return Ok(Vec::new());
        }
        let rows: Vec<Row> = cursor.to_array().map_err(error)?;
        Ok(rows.into_iter().map(|row| row.data).collect())
    }
}

pub(crate) struct DoFollowUpStore {
    storage: SendWrapper<worker::Storage>,
    sql: SqlStorage,
    queue: SendWrapper<RefCell<Option<FollowupQueue<SqlStorage>>>>,
    hub: StreamHub,
}

impl DoFollowUpStore {
    pub(crate) fn new(storage: worker::Storage, hub: StreamHub) -> Self {
        Self {
            sql: storage.sql(),
            storage: SendWrapper::new(storage),
            hub,
            queue: SendWrapper::new(RefCell::default()),
        }
    }
    fn with<T>(&self, f: impl FnOnce(&mut FollowupQueue<SqlStorage>) -> Result<T>) -> Result<T> {
        let mut guard = self.queue.borrow_mut();
        if guard.is_none() {
            *guard = Some(FollowupQueue::new(self.sql.clone())?);
        }
        f(guard.as_mut().ok_or_else(|| error("Missing queue"))?)
    }

    fn transaction<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        self.storage
            .transaction_sync(|| f().map_err(|e| worker::Error::RustError(e.to_string())))
            .map_err(error)
    }

    fn read<T>(&self, sid: &str, f: impl FnOnce(&StoredState) -> T) -> Result<T> {
        self.with(|q| {
            if let Some(entry) = q.hot.get(sid) {
                return Ok(f(&entry.state));
            }
            self.transaction(|| q.state(sid).map(f))
        })
    }
    pub(crate) fn runnable(&self, sid: &str) -> Result<bool> {
        self.read(sid, StoredState::runnable)
    }
    pub(crate) fn state(&self, sid: &str) -> Result<StoredState> {
        self.read(sid, Clone::clone)
    }
    pub(crate) fn list(&self, sid: &str) -> Result<FollowUpListRes> {
        self.read(sid, |s| list(sid, s))
    }
    pub(crate) fn write(&self, sid: &str, state: StoredState) -> Result<()> {
        let list = self.transaction(|| self.with(|q| q.save(sid, state)))?;
        let root = crate::worker_app::turns::session_root(&self.sql, sid);
        self.hub
            .broadcast_followups(sid, Some(&root), serde_json::to_value(list).map_err(error)?);
        Ok(())
    }
    pub(crate) fn pending(&self) -> Result<Vec<String>> {
        let query =
            "SELECT DISTINCT session_id AS data FROM followup_items UNION SELECT key FROM kv
        WHERE namespace='loop_followups' AND key NOT IN (SELECT session_id FROM followup_sessions)";
        self.with(|q| Database::exec(&q.db, query, &[]))
    }
    pub(crate) fn checkpoint(&self, sid: &str) -> Result<Value> {
        let rows = Database::exec(
            &self.sql,
            "SELECT json_object('phase',json_extract(value,'$.phase.phase'),'service',json_extract(value,'$.phase.service'),'turn_id',json_extract(value,'$.turn_id'),'vision',json_extract(value,'$.supports_vision')) AS data FROM kv WHERE namespace='checkpoints' AND key=?",
            &[sid],
        )?;
        rows.first()
            .map(|v| decode(v))
            .transpose()
            .map(Option::unwrap_or_default)
    }
}
fn host_error(err: KernelError) -> HostError {
    HostError::new("followups", err.to_string())
}
use nacho_durable_loop::followups::{HostFuture, Snapshot};

impl FollowUpStore for DoFollowUpStore {
    fn load<'a>(
        &'a self,
        sid: &'a str,
    ) -> HostFuture<'a, std::result::Result<Snapshot, HostError>> {
        Box::pin(async move {
            Ok(Snapshot {
                state: self.state(sid).map_err(host_error)?,
                expected: None,
            })
        })
    }
    fn commit<'a>(
        &'a self,
        sid: &'a str,
        snapshot: Snapshot,
    ) -> HostFuture<'a, std::result::Result<bool, HostError>> {
        Box::pin(async move {
            self.write(sid, snapshot.state).map_err(host_error)?;
            Ok(true)
        })
    }
}
