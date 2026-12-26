use nacho_contracts::topics;
use nacho_contracts::ui::UiSlotUpdatedEvent;
use nacho_contracts::usage::UsageRecord;
use serde_json::json;

use crate::host::{Host, HostError, now_ms};
use crate::manifest::{ID, VIEW_SLOT};
use crate::store::{self, UsageTab};

#[derive(Default)]
pub(crate) struct RecordUpdates {
    last_tick_ms: std::sync::Mutex<Option<u64>>,
}

impl RecordUpdates {
    fn countdown_tick_due(&self, now: u64) -> bool {
        let mut last = self.last_tick_ms.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|at| now.checked_sub(at).is_some_and(|age| age < 60_000)) {
            return false;
        }
        *last = Some(now);
        true
    }

    pub(crate) async fn invalidate<H: Host>(&self, host: &H) {
        if self.countdown_tick_due(now_ms())
            || store::load_state(host).await.tab != UsageTab::Limits
        {
            emit_slot_updated(host).await;
        }
    }

    pub(crate) async fn recorded<H: Host>(
        &self,
        host: &H,
        record: UsageRecord,
    ) -> Result<(), HostError> {
        store::append_record(host, record).await?;
        self.invalidate(host).await;
        emit_usage_updated(host).await;
        Ok(())
    }
}

pub(crate) async fn emit_usage_updated<H: Host>(host: &H) {
    let _ = host
        .emit(topics::USAGE_UPDATED, json!({ "origin": ID }))
        .await;
}

pub(crate) async fn emit_slot_updated<H: Host>(host: &H) {
    let event = UiSlotUpdatedEvent {
        plugin_id: Some(ID.to_owned()),
        surface_id: Some("nacho.ui.shell.window-root".to_owned()),
        slot_id: Some(VIEW_SLOT.to_owned()),
        session_id: None,
        kind: Some("usage_updated".to_owned()),
    };
    if let Ok(payload) = serde_json::to_value(&event) {
        let _ = host.emit(topics::UI_SLOT_UPDATED, payload).await;
    }
}

#[test]
fn countdown_ticks_resume_after_a_minute_or_clock_rollback() {
    let updates = RecordUpdates::default();
    assert!(updates.countdown_tick_due(100));
    assert!(!updates.countdown_tick_due(60_099));
    assert!(updates.countdown_tick_due(60_100));
    assert!(updates.countdown_tick_due(50));
}
