use nacho_contracts::orchestration::{DelegatedTask, WorkState};

use crate::host::Host;
use crate::store::{self, PendingWakeup};

pub(crate) async fn completion_reminder(host: &impl Host, parent: &str) -> Option<String> {
    let entries = store::load_pending_wakeups(host, parent).await.ok()?;
    let mut lines = Vec::new();
    for entry in entries.iter().filter(|entry| !entry.reminded) {
        let Ok(Some(task)) = store::load_task(host, &entry.task_id).await else {
            continue;
        };
        if task.parent_session_id != parent
            || task.updated_seq != entry.updated_seq
            || task.delivered
        {
            continue;
        }
        let status = match task.work_state {
            WorkState::ResultAvailable => "completed",
            WorkState::Failed => "failed",
            WorkState::Cancelled => "cancelled",
            _ => continue,
        };
        if !store::set_reminded(host, entry, true).await {
            continue;
        }
        let id = serde_json::json!({"task_id":task.task_id});
        lines.push(format!(
            "Subagent {} {status}. Read the result with task_status {id}.",
            task.child_session_id
        ));
        if task.work_state == WorkState::Cancelled {
            super::acknowledge_result(host, parent, &task).await;
        }
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

pub(super) async fn reserve_for_wake<'a>(
    host: &impl Host,
    entries: &'a [PendingWakeup],
    tasks: &[DelegatedTask],
) -> Vec<&'a PendingWakeup> {
    let mut claimed = Vec::new();
    for entry in entries.iter().filter(|entry| !entry.reminded) {
        if tasks
            .iter()
            .any(|t| t.task_id == entry.task_id && t.updated_seq == entry.updated_seq)
            && store::set_reminded(host, entry, true).await
        {
            claimed.push(entry);
        }
    }
    claimed
}
