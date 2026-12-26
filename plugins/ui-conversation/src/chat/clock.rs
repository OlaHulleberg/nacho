use nacho_contracts::storage::{KvGetReq, KvGetRes, KvMutation, KvPutReq};
use nacho_contracts::timer::{CancelTimerReq, ScheduleTimerReq};
use nacho_contracts::ui::{TextSize, UiNode, UiPatchEvent, UiPatchOp, UiTone};
use nacho_contracts::{services, topics};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::events::subagents::now_ms;
use crate::host::{Host, call_json, call_void};
use crate::manifest::ID;

pub(crate) const TICK: &str = "nacho.ui.conversation.elapsed";
const CLOCK: &str = "active_clock";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Clock {
    session_id: String,
    started_ms: u64,
}

impl Clock {
    pub(super) fn new(session_id: &str, started_ms: u64) -> Self {
        Self {
            session_id: session_id.to_owned(),
            started_ms,
        }
    }

    fn id(&self) -> String {
        format!("turn-elapsed-{}-{}", self.session_id, self.started_ms)
    }

    pub(super) fn label(&self, now: u64) -> UiNode {
        let seconds = now.saturating_sub(self.started_ms) / 1000;
        let duration = match (seconds / 3600, seconds / 60 % 60, seconds % 60) {
            (0, 0, s) => format!("{s}s"),
            (0, m, s) => format!("{m}m {s}s"),
            (h, m, s) => format!("{h}h {m}m {s}s"),
        };
        UiNode::SelectableText {
            id: self.id(),
            value: format!("Working for {duration}"),
            size: TextSize::Sm,
            tone: UiTone::Muted,
        }
    }

    async fn schedule(&self, host: &impl Host) {
        let request = ScheduleTimerReq {
            timer_id: Some(TICK.into()),
            delay_ms: 1000 - now_ms().saturating_sub(self.started_ms) % 1000,
            topic: TICK.into(),
            payload: json!(null),
            owner_plugin_id: ID.into(),
        };
        let _ = call_void(host, services::TIMER, "schedule", &request).await;
    }
}

async fn read(host: &impl Host, namespace: &str, key: &str) -> Option<serde_json::Value> {
    let req = KvGetReq {
        namespace: namespace.into(),
        key: key.into(),
    };
    let res: KvGetRes = call_json(host, services::STORAGE, "kv_get", &req)
        .await
        .ok()?;
    res.value
}

async fn current(host: &impl Host) -> Option<Clock> {
    serde_json::from_value(read(host, ID, CLOCK).await?).ok()
}

pub(super) async fn sync(host: &impl Host, clock: Option<&Clock>) {
    if current(host).await.as_ref() == clock {
        return;
    }
    let request = KvMutation::ephemeral(KvPutReq {
        namespace: ID.into(),
        key: CLOCK.into(),
        value: json!(clock),
    });
    let _ = call_void(host, services::STORAGE, "kv_put", &request).await;
    if let Some(clock) = clock {
        clock.schedule(host).await;
    } else {
        let req = CancelTimerReq {
            timer_id: TICK.into(),
        };
        let _ = call_void(host, services::TIMER, "cancel", &req).await;
    }
}

pub(crate) async fn stop(host: &impl Host) {
    sync(host, None).await;
}

pub(crate) async fn tick(host: &impl Host) {
    let Some(clock) = current(host).await else {
        return;
    };
    if read(host, "loop_status", &clock.session_id)
        .await
        .is_some_and(|status| status["running"] == false)
    {
        stop(host).await;
        return;
    }
    let patch = UiPatchEvent {
        plugin_id: Some(ID.into()),
        slot_id: Some("center_stage".into()),
        ops: vec![UiPatchOp::ReplaceNodeById {
            id: clock.id(),
            node: Box::new(clock.label(now_ms())),
        }],
    };
    let _ = host.emit(topics::UI_PATCH, json!(patch)).await;
    clock.schedule(host).await;
}

#[test]
fn elapsed_time_handles_clock_skew_and_long_turns() {
    let clock = Clock::new("test", 1000);
    for (now, expected) in [
        (500, "0s"),
        (13_999, "12s"),
        (63_000, "1m 2s"),
        (3_662_000, "1h 1m 1s"),
    ] {
        assert_eq!(
            json!(clock.label(now))["value"],
            format!("Working for {expected}")
        );
    }
}
