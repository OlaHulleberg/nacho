use std::collections::{BTreeSet, VecDeque};

use nacho_contracts::orchestration::{DelegatedTask, WorkState};
use nacho_contracts::services;
use nacho_contracts::storage::{KvGetReq, KvGetRes, KvListReq, KvListRes, KvPutReq};
use serde_json::json;

use crate::host::{Host, HostError, call_json, call_void, decode, encode};

const NAMESPACE_TASKS: &str = "orchestration_tasks";
const NAMESPACE_META: &str = "orchestration_meta";
const SEQ_KEY: &str = "seq";

pub(crate) async fn next_seq<H: Host>(host: &H) -> Result<u64, HostError> {
    let req = KvGetReq {
        namespace: NAMESPACE_META.into(),
        key: SEQ_KEY.into(),
    };
    for _ in 0..32 {
        let res: KvGetRes = call_json(host, services::STORAGE, "kv_get", &req).await?;
        let next = res
            .value
            .as_ref()
            .and_then(|v| v.as_u64())
            .unwrap_or(0)
            .saturating_add(1);
        let write =
            json!({"namespace":NAMESPACE_META,"key":SEQ_KEY,"expected":res.value,"value":next});
        if call_json(host, services::STORAGE, "kv_compare_put", &write).await? {
            return Ok(next);
        }
    }
    Err(HostError::new("conflict", "Task sequence is busy"))
}

pub(crate) async fn save_task<H: Host>(host: &H, task: &DelegatedTask) -> Result<(), HostError> {
    let put = KvPutReq {
        namespace: NAMESPACE_TASKS.to_owned(),
        key: task.task_id.clone(),
        value: encode(task)?,
    };
    call_void(host, services::STORAGE, "kv_put", &put).await
}

pub(crate) async fn load_task<H: Host>(
    host: &H,
    task_id: &str,
) -> Result<Option<DelegatedTask>, HostError> {
    let req = KvGetReq {
        namespace: NAMESPACE_TASKS.to_owned(),
        key: task_id.to_owned(),
    };
    let res: KvGetRes = call_json(host, services::STORAGE, "kv_get", &req).await?;
    match res.value {
        Some(value) => Ok(Some(decode(value)?)),
        None => Ok(None),
    }
}

pub(crate) async fn list_tasks<H: Host>(host: &H) -> Result<Vec<DelegatedTask>, HostError> {
    let req = KvListReq {
        namespace: NAMESPACE_TASKS.to_owned(),
        prefix: String::new(),
    };
    let res: KvListRes = call_json(host, services::STORAGE, "kv_list", &req).await?;
    let mut tasks = Vec::with_capacity(res.entries.len());
    for entry in res.entries {
        if let Ok(task) = serde_json::from_value::<DelegatedTask>(entry.value) {
            tasks.push(task);
        }
    }
    tasks.sort_by_key(|task| std::cmp::Reverse(task.created_seq));
    Ok(tasks)
}

pub(crate) async fn depth_for_parent<H: Host>(
    host: &H,
    parent_session_id: &str,
) -> Result<u32, HostError> {
    let tasks = list_tasks(host).await?;
    let parent_depth = tasks
        .iter()
        .find(|task| task.child_session_id == parent_session_id)
        .map_or(0, |task| task.depth);
    Ok(parent_depth.saturating_add(1))
}

pub(crate) async fn active_children_of<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<usize, HostError> {
    let tasks = list_tasks(host).await?;
    Ok(tasks
        .iter()
        .filter(|task| task.parent_session_id == session_id && is_active(task.work_state))
        .count())
}

pub(crate) fn is_active(state: WorkState) -> bool {
    matches!(state, WorkState::Working | WorkState::WaitingForChildren)
}

pub(crate) async fn find_by_child_session<H: Host>(
    host: &H,
    child_session_id: &str,
) -> Result<Option<DelegatedTask>, HostError> {
    let tasks = list_tasks(host).await?;
    Ok(tasks
        .into_iter()
        .find(|task| task.child_session_id == child_session_id))
}

pub(crate) async fn has_active_task_for_session<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<bool, HostError> {
    let Some(task) = find_by_child_session(host, session_id).await? else {
        return Ok(false);
    };
    Ok(task.work_state == WorkState::Working)
}

pub(crate) async fn undelivered_settled_children<H: Host>(
    host: &H,
    parent_session_id: &str,
) -> Result<Vec<DelegatedTask>, HostError> {
    let tasks = list_tasks(host).await?;
    Ok(tasks
        .into_iter()
        .filter(|task| {
            task.parent_session_id == parent_session_id
                && !task.delivered
                && matches!(
                    task.work_state,
                    WorkState::ResultAvailable | WorkState::Failed
                )
        })
        .collect())
}

pub(crate) async fn descendants_of<H: Host>(
    host: &H,
    root_task_id: &str,
) -> Result<Vec<DelegatedTask>, HostError> {
    let all = list_tasks(host).await?;
    let Some(root) = all.iter().find(|task| task.task_id == root_task_id) else {
        return Ok(Vec::new());
    };
    let mut visited = BTreeSet::new();
    let mut queue = VecDeque::new();
    let mut descendants = Vec::new();
    visited.insert(root.task_id.clone());
    queue.push_back(root.child_session_id.clone());
    while let Some(session_id) = queue.pop_front() {
        for candidate in &all {
            if candidate.parent_session_id == session_id
                && visited.insert(candidate.task_id.clone())
            {
                queue.push_back(candidate.child_session_id.clone());
                descendants.push(candidate.clone());
            }
        }
    }
    Ok(descendants)
}
