use nacho_contracts::decision::{DecisionRecord, DecisionStatus};
use nacho_contracts::services;
use nacho_contracts::storage::{KvListReq, KvListRes};
use serde::{Deserialize, Serialize};

use crate::host::{Host, HostError, call_json, decode};

pub(crate) const NAMESPACE: &str = "decision_projections";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ProjectedDecision {
    #[serde(default)]
    pub deployment: String,
    pub root_session_id: String,
    pub runtime_id: String,
    pub decision: DecisionRecord,
    #[serde(default)]
    pub fetched_at_ms: u64,
}

fn redact(record: &mut DecisionRecord) {
    record.request.handler = Default::default();
}

fn valid(item: &ProjectedDecision) -> bool {
    !item.runtime_id.trim().is_empty()
        && !item.root_session_id.trim().is_empty()
        && !item.decision.id.trim().is_empty()
}

pub(crate) async fn list<H: Host>(host: &H) -> Result<Vec<ProjectedDecision>, HostError> {
    let request = KvListReq {
        namespace: NAMESPACE.to_owned(),
        prefix: String::new(),
    };
    let listed: KvListRes = call_json(host, services::STORAGE, "kv_list", &request).await?;
    let mut out = Vec::with_capacity(listed.entries.len());
    for entry in listed.entries {
        let Ok(mut item) = decode::<ProjectedDecision>(entry.value) else {
            continue;
        };
        redact(&mut item.decision);
        if valid(&item) {
            out.push(item);
        }
    }
    Ok(out)
}

pub(crate) async fn find<H: Host>(
    host: &H,
    decision_id: &str,
) -> Result<Option<ProjectedDecision>, HostError> {
    Ok(list(host)
        .await?
        .into_iter()
        .find(|item| item.decision.id == decision_id))
}

pub(crate) fn pending(record: &DecisionRecord, now: u64) -> bool {
    matches!(
        record.status,
        DecisionStatus::Pending | DecisionStatus::Dispatching
    ) && !record
        .expires_at_ms
        .is_some_and(|expires| now > expires)
}
