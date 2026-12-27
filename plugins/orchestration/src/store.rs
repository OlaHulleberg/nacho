use std::collections::{BTreeSet, VecDeque};

use nacho_contracts::orchestration::{DelegatedTask, TaskView, WorkState};
use nacho_contracts::services;
use nacho_contracts::storage::{
    KvComparePutReq, KvDeleteReq, KvGetReq, KvGetRes, KvListReq, KvListRes, KvPutReq,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void, decode, encode};

const NAMESPACE_TASKS: &str = "orchestration_tasks";
const NAMESPACE_META: &str = "orchestration_meta";
const NAMESPACE_PENDING: &str = "orchestration_pending";
const NAMESPACE_WORKSPACE: &str = "orchestration_workspace";
const NAMESPACE_VIEWS: &str = "orchestration_task_views";
const SEQ_KEY: &str = "seq";
const WAKEUP_KEY_PREFIX: &str = "pending_wakeups:";
const VIEW_KEY_PREFIX: &str = "task_views:";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PendingWakeup {
    #[serde(default)]
    pub parent_session_id: String,
    pub task_id: String,
    pub updated_seq: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reminded: bool,
    #[serde(skip)]
    key: String,
}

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
    tasks.sort_by(|left, right| {
        (left.created_seq, left.task_id.as_str()).cmp(&(right.created_seq, right.task_id.as_str()))
    });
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

#[cfg(test)]
pub(crate) async fn set_task_executing<H: Host>(
    host: &H,
    task_id: &str,
    executing: bool,
) -> Result<(), HostError> {
    let key = format!("executing:{task_id}");
    if executing {
        let put = KvPutReq {
            namespace: NAMESPACE_META.to_owned(),
            key,
            value: json!(true),
        };
        call_void(host, services::STORAGE, "kv_put", &put).await
    } else {
        let delete = KvDeleteReq {
            namespace: NAMESPACE_META.to_owned(),
            key,
        };
        call_void(host, services::STORAGE, "kv_delete", &delete).await
    }
}

#[cfg(test)]
pub(crate) async fn is_task_executing<H: Host>(host: &H, task_id: &str) -> Result<bool, HostError> {
    let req = KvGetReq {
        namespace: NAMESPACE_META.to_owned(),
        key: format!("executing:{task_id}"),
    };
    let res: KvGetRes = call_json(host, services::STORAGE, "kv_get", &req).await?;
    Ok(res.value.is_some())
}

pub(crate) async fn meta(host: &impl Host, key: &str) -> Result<Option<Value>, HostError> {
    let req = KvGetReq {
        namespace: NAMESPACE_META.into(),
        key: key.into(),
    };
    let res: KvGetRes = call_json(host, services::STORAGE, "kv_get", &req).await?;
    Ok(res.value)
}

pub(crate) async fn compare_meta(
    host: &impl Host,
    key: &str,
    expected: Option<Value>,
    value: Value,
) -> Result<bool, HostError> {
    let req = KvComparePutReq {
        expected,
        write: KvPutReq {
            namespace: NAMESPACE_META.into(),
            key: key.into(),
            value,
        },
    };
    call_json(host, services::STORAGE, "kv_compare_put", &req).await
}

pub(crate) async fn remove_meta(
    host: &impl Host,
    key: &str,
    expected: Value,
) -> Result<(), HostError> {
    if compare_meta(
        host,
        key,
        Some(expected),
        json!({"releasing":true,"started_at_ms":host.now_ms()}),
    )
    .await?
    {
        let req = KvDeleteReq {
            namespace: NAMESPACE_META.into(),
            key: key.into(),
        };
        call_void(host, services::STORAGE, "kv_delete", &req).await?;
    }
    Ok(())
}

pub(crate) async fn replace_task(
    host: &impl Host,
    old: &DelegatedTask,
    new: &DelegatedTask,
) -> Result<bool, HostError> {
    let req = KvGetReq {
        namespace: NAMESPACE_TASKS.into(),
        key: old.task_id.clone(),
    };
    let res: KvGetRes = call_json(host, services::STORAGE, "kv_get", &req).await?;
    let Some(raw) = res.value else {
        return Ok(false);
    };
    if raw["updated_seq"] != old.updated_seq
        || raw["delivered"].as_bool().unwrap_or_default() != old.delivered
    {
        return Ok(false);
    }
    let req = KvComparePutReq {
        expected: Some(raw),
        write: KvPutReq {
            namespace: NAMESPACE_TASKS.into(),
            key: old.task_id.clone(),
            value: encode(new)?,
        },
    };
    call_json(host, services::STORAGE, "kv_compare_put", &req).await
}

fn wakeup_prefix(parent_session_id: &str) -> String {
    format!("{WAKEUP_KEY_PREFIX}{parent_session_id}:")
}

fn wakeup_entry_key(parent_session_id: &str, task_id: &str) -> String {
    format!("{WAKEUP_KEY_PREFIX}{parent_session_id}:{task_id}")
}

fn wakeup_parent<'a>(key: &'a str, entry: &'a PendingWakeup) -> Option<&'a str> {
    if !entry.parent_session_id.is_empty() {
        return Some(entry.parent_session_id.as_str());
    }
    key.strip_prefix(WAKEUP_KEY_PREFIX)?
        .rsplit_once(':')
        .map(|(parent, _)| parent)
        .filter(|parent| !parent.is_empty())
}

pub(crate) async fn load_pending_wakeups<H: Host>(
    host: &H,
    parent_session_id: &str,
) -> Result<Vec<PendingWakeup>, HostError> {
    let req = KvListReq {
        namespace: NAMESPACE_PENDING.to_owned(),
        prefix: wakeup_prefix(parent_session_id),
    };
    let res: KvListRes = call_json(host, services::STORAGE, "kv_list", &req).await?;
    let mut entries = Vec::with_capacity(res.entries.len());
    for entry in res.entries {
        if let Ok(mut wakeup) = serde_json::from_value::<PendingWakeup>(entry.value)
            && wakeup_parent(&entry.key, &wakeup) == Some(parent_session_id)
        {
            wakeup.key = entry.key;
            entries.push(wakeup);
        }
    }
    entries.sort_by(|left, right| left.task_id.cmp(&right.task_id));
    Ok(entries)
}

pub(crate) async fn enqueue_pending_wakeup<H: Host>(
    host: &H,
    parent_session_id: &str,
    task_id: &str,
    updated_seq: u64,
) -> Result<(), HostError> {
    let entry = PendingWakeup {
        parent_session_id: parent_session_id.to_owned(),
        task_id: task_id.to_owned(),
        updated_seq,
        reminded: false,
        key: format!(
            "{}:{updated_seq}",
            wakeup_entry_key(parent_session_id, task_id)
        ),
    };
    let req = KvComparePutReq {
        expected: None,
        write: KvPutReq {
            namespace: NAMESPACE_PENDING.to_owned(),
            key: entry.key.clone(),
            value: encode(&entry)?,
        },
    };
    let _: bool = call_json(host, services::STORAGE, "kv_compare_put", &req).await?;
    Ok(())
}

async fn update_flag(
    host: &impl Host,
    key: KvGetReq,
    revision: u64,
    flag: &str,
    value: bool,
) -> Result<bool, HostError> {
    let stored: KvGetRes = call_json(host, services::STORAGE, "kv_get", &key).await?;
    let Some(current) = stored.value else {
        return Ok(false);
    };
    if current["updated_seq"] != revision || current[flag].as_bool().unwrap_or(false) == value {
        return Ok(false);
    }
    let mut updated = current.clone();
    updated[flag] = json!(value);
    let req = KvComparePutReq {
        expected: Some(current),
        write: KvPutReq {
            namespace: key.namespace,
            key: key.key,
            value: updated,
        },
    };
    call_json(host, services::STORAGE, "kv_compare_put", &req).await
}

pub(crate) async fn set_reminded(host: &impl Host, entry: &PendingWakeup, reminded: bool) -> bool {
    let key = KvGetReq {
        namespace: NAMESPACE_PENDING.to_owned(),
        key: entry.key.clone(),
    };
    update_flag(host, key, entry.updated_seq, "reminded", reminded)
        .await
        .unwrap_or(false)
}

pub(crate) async fn remove_pending_wakeups(
    host: &impl Host,
    parent_session_id: &str,
    delivered: &[(String, u64)],
) -> Result<(), HostError> {
    for entry in load_pending_wakeups(host, parent_session_id).await? {
        if delivered
            .iter()
            .any(|(id, seq)| id == &entry.task_id && *seq >= entry.updated_seq)
        {
            let delete = KvDeleteReq {
                namespace: NAMESPACE_PENDING.to_owned(),
                key: entry.key,
            };
            call_void(host, services::STORAGE, "kv_delete", &delete).await?;
        }
    }
    Ok(())
}

pub(crate) async fn mark_delivered(
    host: &impl Host,
    task: &DelegatedTask,
) -> Result<bool, HostError> {
    let key = KvGetReq {
        namespace: NAMESPACE_TASKS.to_owned(),
        key: task.task_id.clone(),
    };
    update_flag(host, key, task.updated_seq, "delivered", true).await
}

pub(crate) async fn list_pending_parents<H: Host>(host: &H) -> Result<Vec<String>, HostError> {
    let req = KvListReq {
        namespace: NAMESPACE_PENDING.to_owned(),
        prefix: WAKEUP_KEY_PREFIX.to_owned(),
    };
    let res: KvListRes = call_json(host, services::STORAGE, "kv_list", &req).await?;
    let mut parents = BTreeSet::new();
    for entry in res.entries {
        if let Ok(wakeup) = serde_json::from_value::<PendingWakeup>(entry.value)
            && let Some(parent) = wakeup_parent(&entry.key, &wakeup)
        {
            parents.insert(parent.to_owned());
        }
    }
    Ok(parents.into_iter().collect())
}

async fn load_workspace_root<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<Option<String>, HostError> {
    let req = KvGetReq {
        namespace: NAMESPACE_WORKSPACE.to_owned(),
        key: session_id.to_owned(),
    };
    let res: KvGetRes = call_json(host, services::STORAGE, "kv_get", &req).await?;
    Ok(res
        .value
        .and_then(|value| {
            value
                .get("root_session_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|root| !root.is_empty())
                .map(str::to_owned)
        }))
}

pub(crate) async fn resolve_workspace_root<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<String, HostError> {
    if let Some(root) = load_workspace_root(host, session_id).await? {
        return Ok(root);
    }
    let tasks = list_tasks(host).await?;
    let mut current = session_id.to_owned();
    let mut visited = BTreeSet::new();
    while visited.insert(current.clone()) {
        let Some(task) = tasks
            .iter()
            .find(|task| task.child_session_id == current)
        else {
            break;
        };
        current = task.parent_session_id.clone();
        if let Some(root) = load_workspace_root(host, &current).await? {
            return Ok(root);
        }
    }
    Ok(current)
}

pub(crate) async fn bind_workspace_root(
    host: &impl Host,
    child_session_id: &str,
    parent_session_id: &str,
) -> Result<(), HostError> {
    let root = resolve_workspace_root(host, parent_session_id).await?;
    put_workspace_root(host, child_session_id, &root).await
}

pub(crate) async fn bind_self_workspace_root(
    host: &impl Host,
    child_session_id: &str,
) -> Result<(), HostError> {
    put_workspace_root(host, child_session_id, child_session_id).await
}

async fn put_workspace_root(
    host: &impl Host,
    child_session_id: &str,
    root: &str,
) -> Result<(), HostError> {
    let put = KvPutReq {
        namespace: NAMESPACE_WORKSPACE.to_owned(),
        key: child_session_id.to_owned(),
        value: json!({ "root_session_id": root }),
    };
    call_void(host, services::STORAGE, "kv_put", &put).await
}

fn view_key(task_id: &str) -> String {
    format!("{VIEW_KEY_PREFIX}{task_id}")
}

pub(crate) async fn project_task_view<H: Host>(
    host: &H,
    view: &TaskView,
) -> Result<(), HostError> {
    let req = KvGetReq {
        namespace: NAMESPACE_VIEWS.to_owned(),
        key: view_key(&view.task_id),
    };
    let res: KvGetRes = call_json(host, services::STORAGE, "kv_get", &req).await?;
    if let Some(existing) = res
        .value
        .and_then(|value| serde_json::from_value::<TaskView>(value).ok())
        && existing.revision >= view.revision
    {
        return Ok(());
    }
    let put = KvPutReq {
        namespace: NAMESPACE_VIEWS.to_owned(),
        key: view_key(&view.task_id),
        value: encode(view)?,
    };
    call_void(host, services::STORAGE, "kv_put", &put).await
}

pub(crate) async fn load_projected_view<H: Host>(
    host: &H,
    task_id: &str,
) -> Result<Option<TaskView>, HostError> {
    let req = KvGetReq {
        namespace: NAMESPACE_VIEWS.to_owned(),
        key: view_key(task_id),
    };
    let res: KvGetRes = call_json(host, services::STORAGE, "kv_get", &req).await?;
    match res.value {
        Some(value) => Ok(Some(decode(value)?)),
        None => Ok(None),
    }
}

pub(crate) async fn list_projected_views<H: Host>(host: &H) -> Result<Vec<TaskView>, HostError> {
    let req = KvListReq {
        namespace: NAMESPACE_VIEWS.to_owned(),
        prefix: VIEW_KEY_PREFIX.to_owned(),
    };
    let res: KvListRes = call_json(host, services::STORAGE, "kv_list", &req).await?;
    let mut views = Vec::with_capacity(res.entries.len());
    for entry in res.entries {
        if let Ok(view) = serde_json::from_value::<TaskView>(entry.value) {
            views.push(view);
        }
    }
    Ok(views)
}

pub(crate) async fn projected_descendants_of<H: Host>(
    host: &H,
    root: &TaskView,
) -> Result<Vec<TaskView>, HostError> {
    let all = list_projected_views(host).await?;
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
