use super::*;
use crate::pool::{
    Runtime,
    turn_gate::{ActiveTurnInfo, TurnGate},
};
use crate::worker_app::{release, worker_failure};
use futures_util::future::join_all;
use std::sync::Arc;
use worker::{Env, SqlStorage};

pub fn now() -> u64 {
    js_sys::Date::now() as u64
}
fn build() -> String {
    release()["build_id"].as_str().unwrap_or("local").into()
}
pub struct Context {
    pub sql: SqlStorage,
    pub env: Env,
    pub gate: Rc<TurnGate>,
    pub alarms: Arc<crate::alarm::Owner>,
    pub coord: Rc<Coordinator>,
}
impl Context {
    pub fn from_runtime(r: &Runtime<'_>) -> Self {
        Self {
            sql: r.state.storage().sql(),
            env: r.env.clone(),
            gate: r.turn_gate.clone(),
            alarms: r.owner.clone(),
            coord: r.updates.clone(),
        }
    }
    fn matching(&self, id: &str) -> Result<Option<DurableUpdateState>, KernelError> {
        Ok(current(&self.sql)?.filter(|a| a.update_id == id))
    }
    fn enqueue(&self, id: &str, t: &ActiveTurnInfo, kind: &str) -> Result<(), KernelError> {
        self.sql
            .exec(
                crate::update_sql::QUEUE,
                vec![
                    t.session_id.clone().into(),
                    t.root_id.clone().into(),
                    id.into(),
                    kind.into(),
                    t.harness_id.clone().unwrap_or_default().into(),
                    (now() as i64).into(),
                ],
            )
            .map_err(worker_failure)?;
        Ok(())
    }
    fn rows(&self, id: &str) -> Result<Vec<Value>, KernelError> {
        self.sql
            .exec(crate::update_sql::LIST, vec![id.into()])
            .and_then(|c| c.to_array())
            .map_err(worker_failure)
    }
    pub fn unqueue(&self, sid: &str, id: &str) -> Result<(), KernelError> {
        self.sql
            .exec(crate::update_sql::UNQUEUE, vec![sid.into(), id.into()])
            .map_err(worker_failure)?;
        Ok(())
    }
    pub fn admit(&self, body: &Value, heartbeat: bool) -> Result<Value, KernelError> {
        let sid = body["session_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| KernelError::plugin("gate", "Missing session id"))?;
        let t = ActiveTurnInfo {
            session_id: sid.into(),
            root_id: body["root_id"].as_str().unwrap_or(sid).into(),
            harness_id: body["harness_id"].as_str().map(String::from),
            last_seen_ms: now(),
        };
        if !heartbeat
            && let Some(a) = current(&self.sql)?.filter(|a| a.blocks(t.harness_id.as_deref()))
        {
            self.enqueue(
                &a.update_id,
                &t,
                if body["kind"] == "queued_launch" {
                    "queued_launch"
                } else {
                    "queued_turn"
                },
            )?;
            return Ok(json!({"admitted":false,"update_id":a.update_id,"phase":a.phase}));
        }
        self.gate.record_turn(t)?;
        Ok(json!({"admitted":true}))
    }
    pub fn progress(&self) -> Result<(), KernelError> {
        if let Some(mut a) = current(&self.sql)?.filter(|a| a.phase == UpdatePhase::Pausing) {
            a.paused_count = a
                .total_to_pause
                .saturating_sub(self.gate.conflicting_turns(&a.target, now()).len());
            a.save(&self.sql)?;
        }
        Ok(())
    }
    async fn alarm(&self, ms: u64) -> Result<(), KernelError> {
        self.alarms
            .schedule_detached(crate::busy::timer("pool", ms))
            .await
    }
    pub async fn start(&self, target: UpdateTarget) -> Result<String, KernelError> {
        self.alarm(30_000).await?;
        if current(&self.sql)?.is_some() {
            return Err(KernelError::plugin("busy", "Update in progress"));
        }
        let turns = self.gate.conflicting_turns(&target, now());
        let a = DurableUpdateState::new(target, now(), turns.len(), build());
        a.save(&self.sql)?;
        for t in turns {
            self.enqueue(&a.update_id, &t, "paused_mid_turn")?;
        }
        Ok(a.update_id)
    }
    async fn send_pause(&self, a: &DurableUpdateState, force: bool) {
        let turns = self.gate.conflicting_turns(&a.target, now());
        let grace_ms = if force { 0 } else { PAUSE_GRACE_MS };
        let work = join_all(turns.iter().map(|t| async move {
            let body = json!({
            "session_id":t.session_id,
            "update_id":a.update_id,
            "force":force,
            "grace_ms":grace_ms
            });
            let _ = crate::sandbox_cf::object_request::<_, Value>(
                &self.env,
                &t.root_id,
                "https://nacho.internal/internal/update-pause",
                &body,
            )
            .await;
        }));
        let _ = crate::deadline::within(if force { 4500 } else { PAUSE_GRACE_MS }, work).await;
    }
    pub async fn pause(&self, id: &str) -> Result<bool, KernelError> {
        let Some(a) = self.matching(id)? else {
            return Ok(false);
        };
        if a.phase == UpdatePhase::Pausing {
            let wait = async {
                let sending = self.send_pause(&a, false);
                let idle = async {
                    if let Some(rx) = self.gate.subscribe_target_idle(&a.target, now()) {
                        let _ = rx.await;
                    }
                };
                futures_util::pin_mut!(sending, idle);
                if let futures_util::future::Either::Left((_, idle)) =
                    futures_util::future::select(sending, idle).await
                {
                    idle.await;
                }
            };
            let _ = futures_util::join!(
                crate::deadline::within(a.pause_deadline_ms.saturating_sub(now()), wait),
                crate::deadline::within(1000, crate::account::notify_pool_changed(&self.env))
            );
            if !self
                .matching(id)?
                .is_some_and(|a| a.phase == UpdatePhase::Pausing)
            {
                return Ok(false);
            }
            self.send_pause(&a, true).await;
        }
        let Some(mut a) = self
            .matching(id)?
            .filter(|a| a.phase != UpdatePhase::Resuming)
        else {
            return Ok(false);
        };
        a.phase = UpdatePhase::Updating;
        a.save(&self.sql)?;
        let _ = crate::deadline::within(1000, crate::account::notify_pool_changed(&self.env)).await;
        Ok(true)
    }
    pub async fn control(&self, method: &str) -> Result<Value, KernelError> {
        let Some(a) = current(&self.sql)?.filter(|a| a.phase == UpdatePhase::Pausing) else {
            return Ok(json!({"ok":false,"outcome":"skipped"}));
        };
        self.gate.end_grace();
        if method == "cancel_update" {
            self.resume_paused_for_update(&a.update_id).await?;
        }
        Ok(json!({"ok":true,"outcome":"applied"}))
    }
    async fn ack(&self, row: &Value) -> Result<(), KernelError> {
        let root = row["root_id"].as_str().unwrap_or_default();
        let ack = crate::sandbox_cf::object_request::<_, Value>(
            &self.env,
            root,
            "https://nacho.internal/internal/update-resume",
            row,
        )
        .await;
        if matches!(ack,Ok(v) if v["ok"]==true) {
            let id = row["update_id"].as_str().unwrap_or_default();
            if let Some(mut a) = self.matching(id)? {
                self.unqueue(row["session_id"].as_str().unwrap_or_default(), id)?;
                a.resumed_count = (a.resumed_count + 1).min(a.total_to_pause);
                a.save(&self.sql)?;
            }
        }
        Ok(())
    }
    pub async fn resume_paused_for_update(&self, id: &str) -> Result<(), KernelError> {
        let Some(mut a) = self.matching(id)? else {
            return Ok(());
        };
        let rows = self.rows(id)?;
        a.begin_resume(rows.len());
        a.save(&self.sql)?;
        let _ = crate::deadline::within(1000, crate::account::notify_pool_changed(&self.env)).await;
        let _ =
            crate::deadline::within(15_000, join_all(rows.iter().map(|row| self.ack(row)))).await;
        if self.matching(id)?.is_some() {
            if self.rows(id)?.is_empty() {
                self.sql
                    .exec(
                        "DELETE FROM kv WHERE namespace='pool_updates' AND key='active_update'",
                        vec![],
                    )
                    .map_err(worker_failure)?;
            } else {
                self.alarm(5000).await?;
            }
        }
        let _ = crate::deadline::within(1000, crate::account::notify_pool_changed(&self.env)).await;
        Ok(())
    }
    pub async fn reconcile(&self, alarm: bool) -> Result<(), KernelError> {
        let Some(a) = current(&self.sql)? else {
            return Ok(());
        };
        if !alarm && a.phase == UpdatePhase::Resuming {
            return Ok(());
        }
        let mut lease = deploy_lease::read_state(&self.sql)?;
        if deploy_lease::reconcile(
            &mut lease,
            &build(),
            release()["sequence"].as_u64().unwrap_or_default(),
            now(),
        ) {
            deploy_lease::write_state(&self.sql, &lease)?;
        }
        if a.recover(
            now(),
            &build(),
            lease.active.map(|l| l.lease_id),
            self.coord.is_busy(),
        ) {
            self.resume_paused_for_update(&a.update_id).await?;
        } else if alarm {
            self.alarm(30_000).await?;
        }
        Ok(())
    }
}
