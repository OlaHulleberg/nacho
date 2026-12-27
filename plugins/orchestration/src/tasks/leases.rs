use super::*;
use serde::Serialize;

const GRACE_MS: u64 = 10_000;

#[derive(Clone, Default, Deserialize, Serialize, PartialEq)]
pub(super) enum Kind {
    #[default]
    Initial,
    Followup,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct TaskLease {
    token: u64,
    kind: Kind,
    started_at_ms: u64,
    baseline_turn_id: u64,
    epoch: u64,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct TaskTurn {
    pub baseline_turn_id: u64,
    pub settled_turn_id: Option<u64>,
    pub settled_state: Option<WorkState>,
    pub prior_result: Option<PriorResult>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct PriorResult {
    pub summary: Option<String>,
    pub error: Option<String>,
    pub delivered: bool,
}

pub(super) async fn turn(host: &impl Host, id: &str) -> Result<TaskTurn, HostError> {
    let raw = store::meta(host, &format!("task_turn:{id}")).await?;
    Ok(raw
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default())
}

pub(super) async fn save_turn(
    host: &impl Host,
    task: &DelegatedTask,
    turn: &TaskTurn,
) -> Result<bool, HostError> {
    let key = format!("task_turn:{}", task.task_id);
    let raw = store::meta(host, &key).await?;
    if load_required(host, &task.task_id).await?.updated_seq != task.updated_seq {
        return Ok(false);
    }
    store::compare_meta(host, &key, raw, encode(turn)?).await
}

fn fresh(host: &impl Host, raw: &Value) -> bool {
    raw["started_at_ms"]
        .as_u64()
        .is_some_and(|start| start > 0 && host.now_ms().saturating_sub(start) <= GRACE_MS)
}

pub(super) async fn leased(host: &impl Host, id: &str) -> Result<bool, HostError> {
    for prefix in ["exec_claim", "exec_lease"] {
        if store::meta(host, &format!("{prefix}:{id}"))
            .await?
            .is_some_and(|v| fresh(host, &v))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) async fn acquire_exec_claim(
    host: &impl Host,
    task: &DelegatedTask,
    kind: Kind,
    baseline: u64,
) -> Result<bool, HostError> {
    let id = &task.task_id;
    let key = format!("exec_claim:{id}");
    let old = store::meta(host, &key).await?;
    if old.as_ref().is_some_and(|v| fresh(host, v)) {
        return Ok(false);
    }
    let mirror = format!("exec_lease:{id}");
    let previous = store::meta(host, &mirror).await?;
    if previous.as_ref().is_some_and(|v| fresh(host, v)) {
        return Ok(false);
    }
    let lease = TaskLease {
        token: store::next_seq(host).await?,
        kind,
        started_at_ms: host.now_ms(),
        baseline_turn_id: baseline,
        epoch: task.updated_seq,
    };
    let value = encode(&lease)?;
    if !store::compare_meta(host, &key, old, value.clone()).await? {
        return Ok(false);
    }
    if load_required(host, id).await?.updated_seq != task.updated_seq
        || !store::compare_meta(host, &mirror, previous, value.clone()).await?
    {
        store::remove_meta(host, &key, value).await?;
        return Ok(false);
    }
    Ok(true)
}

pub(super) async fn clear(host: &impl Host, task: &DelegatedTask) {
    for prefix in ["executing", "exec_lease", "exec_claim"] {
        let key = format!("{prefix}:{}", task.task_id);
        let Ok(Some(raw)) = store::meta(host, &key).await else {
            continue;
        };
        if raw["epoch"]
            .as_u64()
            .is_some_and(|epoch| epoch >= task.updated_seq && fresh(host, &raw))
        {
            continue;
        }
        let _ = store::remove_meta(host, &key, raw).await;
    }
}
