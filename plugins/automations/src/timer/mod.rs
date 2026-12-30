mod approval;
mod execution;
mod tools;

use nacho_contracts::llm::PermissionMode;
use nacho_contracts::services;
use nacho_contracts::session::GetSessionRes;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::host::{Host, HostError, call_json};
use crate::model::{Action, Automation};
use crate::{program, store, webhook};

pub(crate) use approval::resolve;
pub(crate) use execution::{authorize_run, run, tick};
pub(crate) use tools::{definitions, submit};

pub(crate) const KIND: &str = "timer";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Program {
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_zone: Option<nacho_contracts::permissions::ZoneGrants>,
    permission_mode: PermissionMode,
    revision: u64,
    lease_until_ms: u64,
}

impl Program {
    pub(crate) fn revoke(&mut self) {
        self.revision = self.revision.saturating_add(1);
        self.lease_until_ms = 0;
    }

    pub(crate) fn lease_deadline(&self) -> Option<u64> {
        (self.lease_until_ms != 0).then_some(self.lease_until_ms)
    }
}

#[derive(Serialize, Deserialize)]
struct Plan {
    previous: Option<Automation>,
    next: Automation,
}

fn invalid(message: &str) -> HostError {
    HostError::new("invalid_timer", message)
}

async fn owner_mode(host: &impl Host, session: &str) -> Result<PermissionMode, HostError> {
    let result: GetSessionRes = call_json(
        host,
        services::SESSION,
        "get_session",
        &json!({"id":session}),
    )
    .await?;
    if !webhook::valid_session(session)
        || result
            .session
            .is_none_or(|s| s.id != session || s.is_subagent())
    {
        return Err(invalid("Create timers in a top-level thread"));
    }
    program::mode(host, session).await
}

async fn owned(host: &impl Host, session: &str, id: &str) -> Result<Automation, HostError> {
    let zone=crate::api::session_zone(host,session).await?;
    store::load(host, id)
        .await?
        .filter(|item| {
            item.zone_id==zone && item.kind == KIND
                && item.target_session_id == session
                && matches!(item.action, Action::Program(_))
        })
        .ok_or_else(|| invalid("Timer not found in this thread"))
}

pub(crate) async fn check_access(
    host: &impl Host,
    session: &str,
    family: &str,
    id: &str,
) -> Result<(), HostError> {
    if family == KIND {
        owned(host, session, id).await?;
    } else if id.starts_with("timer-") {
        return Err(invalid("Manage timers with timer_* in the owning thread"));
    }
    Ok(())
}
