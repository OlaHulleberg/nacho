use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use futures_channel::oneshot;

use super::updates::UpdateTarget;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct ActiveTurnInfo {
    pub session_id: String,
    pub root_id: String,
    pub harness_id: Option<String>,
    pub last_seen_ms: u64,
}

#[derive(Default)]
struct State {
    active: BTreeMap<String, ActiveTurnInfo>,
    waiters: Vec<(UpdateTarget, oneshot::Sender<()>)>,
}

#[derive(Clone, Default)]
pub(crate) struct TurnGate {
    state: Rc<RefCell<State>>,
    #[cfg(target_arch = "wasm32")]
    sql: std::cell::OnceCell<worker::SqlStorage>,
}
impl TurnGate {
    #[cfg(target_arch = "wasm32")]
    pub fn restore(&self, sql: worker::SqlStorage) -> Result<bool, nacho_kernel::KernelError> {
        if self.sql.get().is_some() {
            return Ok(false);
        }
        use crate::worker_app::worker_failure;
        crate::storage_do::ensure_tables(&sql)?;
        sql.exec(crate::update_sql::PAUSED, vec![])
            .map_err(worker_failure)?;
        sql.exec(crate::update_sql::ACTIVE, vec![])
            .map_err(worker_failure)?;
        let rows: Vec<ActiveTurnInfo> = sql
            .exec("SELECT * FROM active_turns", vec![])
            .and_then(|c| c.to_array())
            .map_err(worker_failure)?;
        let _ = self.sql.set(sql);
        for row in rows {
            self.state
                .borrow_mut()
                .active
                .insert(row.session_id.clone(), row);
        }
        Ok(true)
    }
    fn prune(&self, now: u64) {
        let mut state = self.state.borrow_mut();
        let count = state.active.len();
        state
            .active
            .retain(|_, t| crate::busy::recent(Some(t.last_seen_ms), now));
        #[cfg(target_arch = "wasm32")]
        if count != state.active.len()
            && let Some(sql) = self.sql.get()
        {
            let _ = sql.exec(
                "DELETE FROM active_turns WHERE last_seen_ms<=?",
                vec![(now.saturating_sub(crate::busy::TTL_MS) as i64).into()],
            );
        }
        #[cfg(not(target_arch = "wasm32"))]
        let _ = count;
        let State { active, waiters } = &mut *state;
        for (_, tx) in waiters.extract_if(.., |(target, tx)| {
            tx.is_canceled()
                || !active
                    .values()
                    .any(|t| target.conflicts(t.harness_id.as_deref()))
        }) {
            let _ = tx.send(());
        }
    }
    pub fn record_turn(&self, info: ActiveTurnInfo) -> Result<(), nacho_kernel::KernelError> {
        #[cfg(target_arch = "wasm32")]
        if let Some(sql) = self.sql.get() {
            sql.exec(
                crate::update_sql::RECORD,
                vec![
                    info.session_id.clone().into(),
                    info.root_id.clone().into(),
                    info.harness_id.clone().unwrap_or_default().into(),
                    (info.last_seen_ms as i64).into(),
                ],
            )
            .map_err(crate::worker_app::worker_failure)?;
        }
        let now = info.last_seen_ms;
        self.state
            .borrow_mut()
            .active
            .insert(info.session_id.clone(), info);
        self.prune(now);
        Ok(())
    }
    pub fn finish_turn(&self, id: &str, now: u64) -> Result<bool, nacho_kernel::KernelError> {
        #[cfg(target_arch = "wasm32")]
        if let Some(sql) = self.sql.get() {
            sql.exec(crate::update_sql::FINISH, vec![id.into()])
                .map_err(crate::worker_app::worker_failure)?;
        }
        self.state.borrow_mut().active.remove(id);
        Ok(!self.has_active_turns(now))
    }
    pub fn end_grace(&self) {
        for (_, tx) in self.state.borrow_mut().waiters.drain(..) {
            let _ = tx.send(());
        }
    }
    pub fn has_active_turns(&self, now: u64) -> bool {
        self.prune(now);
        !self.state.borrow().active.is_empty()
    }
    pub fn conflicting_turns(&self, target: &UpdateTarget, now: u64) -> Vec<ActiveTurnInfo> {
        self.prune(now);
        self.state
            .borrow()
            .active
            .values()
            .filter(|t| target.conflicts(t.harness_id.as_deref()))
            .cloned()
            .collect()
    }
    pub fn subscribe_target_idle(
        &self,
        target: &UpdateTarget,
        now: u64,
    ) -> Option<oneshot::Receiver<()>> {
        if self.conflicting_turns(target, now).is_empty() {
            return None;
        }
        let (tx, rx) = oneshot::channel();
        self.state.borrow_mut().waiters.push((target.clone(), tx));
        Some(rx)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scope_and_wake() {
        let gate = TurnGate::default();
        for id in ["native", "codex", "claude"] {
            gate.record_turn(ActiveTurnInfo {
                session_id: id.into(),
                root_id: "root".into(),
                harness_id: (id != "native").then(|| id.into()),
                last_seen_ms: 100,
            })
            .unwrap();
        }
        let codex = UpdateTarget::Harness("codex".into());
        for (target, n) in [
            (&codex, 1),
            (&UpdateTarget::Proxy, 2),
            (&UpdateTarget::AllHarnesses, 2),
            (&UpdateTarget::Worker, 3),
        ] {
            assert_eq!(gate.conflicting_turns(target, 101).len(), n);
        }
        let mut rx = gate.subscribe_target_idle(&codex, 101).unwrap();
        assert!(!gate.finish_turn("claude", 102).unwrap());
        assert_eq!(rx.try_recv(), Ok(None));
        assert!(!gate.finish_turn("codex", 102).unwrap());
        assert_eq!(rx.try_recv(), Ok(Some(())));
        let mut interrupted = gate
            .subscribe_target_idle(&UpdateTarget::Worker, 103)
            .unwrap();
        gate.end_grace();
        assert_eq!(interrupted.try_recv(), Ok(Some(())));
        assert!(gate.has_active_turns(104));
        assert!(!gate.has_active_turns(100 + crate::busy::TTL_MS));
    }
}
