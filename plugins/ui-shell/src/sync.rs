use nacho_contracts::services;
use nacho_contracts::storage::{KvGetReq, KvGetRes, KvMutation, KvPutReq};
use nacho_contracts::topics;
use nacho_contracts::ui::{UiPatchEvent, UiSlotUpdatedEvent};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::cache::SlotCache;
use crate::host::{Host, call_json, call_void, encode};

pub(crate) const SUBSCRIBED_TOPICS: [&str; 18] = [
    topics::CHANNELS_UPDATED,
    topics::PERMISSIONS_UPDATED,
    topics::UI_UPDATED,
    topics::UI_SLOT_UPDATED,
    topics::UI_PATCH,
    topics::SESSION_EVENT,
    topics::AGENT_STEP,
    topics::AGENT_THINKING,
    topics::AGENT_DELTA,
    topics::AGENT_TOOL_CALL,
    topics::AGENT_TOOL_RESULT,
    topics::EXEC_OUTPUT,
    topics::AGENT_DONE,
    topics::AGENT_CANCELLED,
    topics::ORCHESTRATION_UPDATED,
    topics::SWARM_UPDATED,
    topics::GITHUB_UPDATED,
    topics::PLUGIN_DEACTIVATED,
];

#[cfg_attr(not(all(target_arch = "wasm32", target_os = "wasi")), allow(dead_code))]
const SYNC_NAMESPACE: &str = "ui_shell_sync";
#[cfg_attr(not(all(target_arch = "wasm32", target_os = "wasi")), allow(dead_code))]
const SYNC_KEY: &str = "journal";
#[cfg_attr(not(all(target_arch = "wasm32", target_os = "wasi")), allow(dead_code))]
const MAX_SYNC_EVENTS: usize = 64;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) enum SyncOp {
    Patch(UiPatchEvent),
    Slot(UiSlotUpdatedEvent),
    Stream,
    CenterStage,
    UiUpdated(Option<Value>),
    AllSlots,
    All,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct SyncEvent {
    pub(crate) seq: u64,
    pub(crate) op: SyncOp,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct SyncJournal {
    pub(crate) epoch: u64,
    pub(crate) seq: u64,
    pub(crate) full_slots_seq: u64,
    pub(crate) full_meta_seq: u64,
    #[serde(default)]
    pub(crate) events: Vec<SyncEvent>,
}

#[derive(Debug, Clone, Copy, Default)]
#[cfg_attr(not(all(target_arch = "wasm32", target_os = "wasi")), allow(dead_code))]
pub(crate) struct SyncCursor {
    pub(crate) epoch: u64,
    pub(crate) seq: u64,
}

pub(crate) fn classify_event(topic: &str, body: &[u8]) -> Option<SyncOp> {
    match topic {
        topics::CHANNELS_UPDATED => Some(SyncOp::UiUpdated(Some(
            serde_json::json!({"kind":"channels"}),
        ))),
        topics::UI_PATCH => {
            let event = serde_json::from_slice::<UiPatchEvent>(body).ok()?;
            (!event.ops.is_empty()).then_some(SyncOp::Patch(event))
        }
        topics::UI_SLOT_UPDATED => {
            let event = serde_json::from_slice::<UiSlotUpdatedEvent>(body).unwrap_or_default();
            Some(SyncOp::Slot(event))
        }
        topics::AGENT_DELTA | topics::EXEC_OUTPUT => Some(SyncOp::Stream),
        topics::AGENT_STEP
        | topics::AGENT_THINKING
        | topics::AGENT_TOOL_CALL
        | topics::AGENT_TOOL_RESULT
        | topics::ORCHESTRATION_UPDATED => Some(SyncOp::CenterStage),
        topics::PERMISSIONS_UPDATED => Some(SyncOp::UiUpdated(Some(
            serde_json::json!({"kind":"permissions"}),
        ))),
        topics::UI_UPDATED => Some(SyncOp::UiUpdated(
            serde_json::from_slice::<Value>(body).ok(),
        )),
        topics::PLUGIN_DEACTIVATED => Some(SyncOp::All),
        _ => Some(SyncOp::AllSlots),
    }
}

#[cfg_attr(not(all(target_arch = "wasm32", target_os = "wasi")), allow(dead_code))]
pub(crate) fn is_stream_op(op: &SyncOp) -> bool {
    match op {
        SyncOp::Stream => true,
        SyncOp::UiUpdated(Some(value)) => matches!(
            value.get("kind").and_then(Value::as_str),
            Some("stream" | "exec_stream")
        ),
        _ => false,
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn now_epoch_us() -> u64 {
    0
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[cfg_attr(not(all(target_arch = "wasm32", target_os = "wasi")), allow(dead_code))]
fn now_epoch_us() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_micros()).unwrap_or(u64::MAX))
}

#[cfg_attr(not(all(target_arch = "wasm32", target_os = "wasi")), allow(dead_code))]
impl SyncJournal {
    pub(crate) fn reset(prev_epoch: u64) -> Self {
        Self {
            epoch: now_epoch_us().max(prev_epoch.wrapping_add(1)).max(1),
            seq: 1,
            full_slots_seq: 1,
            full_meta_seq: 1,
            events: Vec::new(),
        }
    }

    pub(crate) fn record(&mut self, op: SyncOp) {
        self.seq = self.seq.saturating_add(1);
        match op {
            SyncOp::All => {
                self.full_meta_seq = self.seq;
                self.full_slots_seq = self.seq;
                self.events.clear();
            }
            SyncOp::AllSlots => {
                self.full_slots_seq = self.seq;
                self.events.clear();
            }
            other => {
                self.events.push(SyncEvent {
                    seq: self.seq,
                    op: other,
                });
                if self.events.len() > MAX_SYNC_EVENTS {
                    let excess = self.events.len() - MAX_SYNC_EVENTS;
                    self.events.drain(..excess);
                }
            }
        }
    }

    pub(crate) fn apply_to(&self, cache: &mut SlotCache, cursor: &mut SyncCursor) {
        if self.epoch == 0 {
            return;
        }
        if cursor.epoch != self.epoch {
            cache.mark_all_dirty();
            cursor.epoch = self.epoch;
            cursor.seq = self.seq;
            return;
        }
        if self.seq <= cursor.seq {
            return;
        }
        let missed = self
            .events
            .first()
            .is_some_and(|first| first.seq > cursor.seq + 1)
            && self.full_slots_seq <= cursor.seq;
        if missed || self.full_meta_seq > cursor.seq {
            cache.mark_all_dirty();
            self.replay_after(cache, self.full_meta_seq.max(cursor.seq));
        } else if self.full_slots_seq > cursor.seq {
            cache.mark_all_slots_dirty();
            self.replay_after(cache, self.full_slots_seq.max(cursor.seq));
        } else {
            self.replay_after(cache, cursor.seq);
        }
        cursor.seq = self.seq;
    }

    fn replay_after(&self, cache: &mut SlotCache, floor: u64) {
        for entry in &self.events {
            if entry.seq > floor {
                let _ = cache.apply_sync_op(&entry.op);
            }
        }
    }
}

#[cfg_attr(not(all(target_arch = "wasm32", target_os = "wasi")), allow(dead_code))]
pub(crate) async fn load_journal<H: Host>(host: &H) -> Option<SyncJournal> {
    let req = KvGetReq {
        namespace: SYNC_NAMESPACE.to_owned(),
        key: SYNC_KEY.to_owned(),
    };
    let res: KvGetRes = call_json(host, services::STORAGE, "kv_get", &req)
        .await
        .ok()?;
    serde_json::from_value(res.value?).ok()
}

#[cfg_attr(not(all(target_arch = "wasm32", target_os = "wasi")), allow(dead_code))]
pub(crate) async fn save_journal<H: Host>(host: &H, journal: &SyncJournal) {
    let Ok(value) = encode(journal) else {
        return;
    };
    let req = KvPutReq {
        namespace: SYNC_NAMESPACE.to_owned(),
        key: SYNC_KEY.to_owned(),
        value,
    };
    let _ = call_void(
        host,
        services::STORAGE,
        "kv_put",
        &KvMutation::ephemeral(req),
    )
    .await;
}

#[cfg(target_os = "wasi")]
pub(crate) fn append(op: &SyncOp) -> Result<SyncJournal, nacho_sdk::PluginError> {
    nacho_sdk::ephemeral::Ephemeral(SYNC_NAMESPACE).update(SYNC_KEY, |journal: &mut SyncJournal| {
        if journal.epoch == 0 {
            *journal = SyncJournal::reset(0);
        }
        journal.record(op.clone());
    })
}
