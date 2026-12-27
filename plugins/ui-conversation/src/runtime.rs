use crate::projects;
use nacho_contracts::projects::ProjectInfo;
use nacho_contracts::runtime::CAPABILITY_REMOTE_WORKSPACE;
use nacho_contracts::runtime::{
    GetThreadRuntimeReq, ListRuntimesRes, RuntimeReadiness, RuntimeTarget, ThreadRuntimeRes,
};
use nacho_contracts::services;
use nacho_contracts::storage::{KvGetReq, KvGetRes};
use serde_json::Value;

use crate::host::{Host, HostError, call_json};

pub(crate) const DEFAULT_ID: &str = "local";
pub(crate) const DEFAULT_LABEL: &str = "This machine";
pub(crate) const DEFAULT_ICON: &str = "laptop";

pub(crate) struct RuntimeView {
    pub list: ListRuntimesRes,
    pub active: RuntimeTarget,
}

pub(crate) fn default_target() -> RuntimeTarget {
    RuntimeTarget {
        id: DEFAULT_ID.to_owned(),
        plugin_id: "nacho.runtime.local".to_owned(),
        service: "service.runtime.local".to_owned(),
        label: DEFAULT_LABEL.to_owned(),
        icon: DEFAULT_ICON.to_owned(),
        description: "Direct files, shell and Git".to_owned(),
        connection_id: Some("local".to_owned()),
        priority: 0,
        enabled: true,
        readiness: RuntimeReadiness::Ready,
        status_detail: None,
        connect_action: None,
        connect_label: None,
        disconnect_action: None,
        deploy_plan: None,
        inventory: None,
        capabilities: Vec::new(),
    }
}

pub(crate) fn fallback_list() -> ListRuntimesRes {
    ListRuntimesRes {
        runtimes: vec![default_target()],
        default_runtime_id: DEFAULT_ID.to_owned(),
    }
}

pub(crate) fn turn_rejected(error: &HostError) -> bool {
    matches!(error.code.as_str(), "runtime_unavailable" | "turn_busy")
        || error.message.contains("[runtime_unavailable]")
        || error.message.starts_with("plugin error [turn_busy]:")
}

pub(crate) async fn stored_owner(
    host: &impl Host,
    session_id: &str,
) -> Result<Option<String>, HostError> {
    let request = KvGetReq {
        namespace: "runtime_threads".into(),
        key: session_id.into(),
    };
    let stored: KvGetRes = call_json(host, services::STORAGE, "kv_get", &request).await?;
    stored.value.map(crate::host::decode).transpose()
}

pub(crate) async fn turn_call<T: serde::de::DeserializeOwned>(
    host: &impl Host,
    session_id: &str,
    method: &str,
    request: &impl serde::Serialize,
) -> Result<T, HostError> {
    let error = match call_json(host, services::RUNTIMES, method, request).await {
        Ok(value) => return Ok(value),
        Err(error) => error,
    };
    if turn_rejected(&error) {
        return Err(error);
    }
    if runtime_missing(&error) {
        if let Some(owner) = stored_owner(host, session_id).await?
            && owner != DEFAULT_ID
        {
            return Err(HostError::new(
                "runtime_unavailable",
                format!(
                    "Runtime {owner} is unavailable. Enable or reconnect it and retry. {}",
                    error.message
                ),
            ));
        }
        return call_json(host, services::LOOP, method, request).await;
    }
    Err(error)
}

fn runtime_missing(error: &HostError) -> bool {
    matches!(
        error.code.as_str(),
        "unknown" | "service_not_found" | "unknown_service"
    ) || error
        .message
        .contains(&format!("service '{}' not found", services::RUNTIMES))
}

pub(crate) async fn list<H: Host>(host: &H) -> ListRuntimesRes {
    match call_json::<_, _, ListRuntimesRes>(host, services::RUNTIMES, "list", &Value::Null).await {
        Ok(list) => normalize(list),
        Err(_) => fallback_list(),
    }
}

fn normalize(mut list: ListRuntimesRes) -> ListRuntimesRes {
    if list.runtimes.is_empty() {
        list.runtimes.push(default_target());
    }
    if list.default_runtime_id.is_empty() {
        list.default_runtime_id = default_id(&list);
    }
    list
}

pub(crate) async fn view<H: Host>(host: &H, session_id: Option<&str>) -> RuntimeView {
    let list = list(host).await;
    let active_id = active_id(host, session_id, &list).await;
    let active = resolve(&list, &active_id);
    RuntimeView { list, active }
}

pub(crate) async fn active_id<H: Host>(
    host: &H,
    session_id: Option<&str>,
    list: &ListRuntimesRes,
) -> String {
    let Some(session_id) = session_id else {
        return default_id(list);
    };
    let request = GetThreadRuntimeReq {
        session_id: session_id.to_owned(),
    };
    match call_json::<_, _, ThreadRuntimeRes>(
        host,
        services::RUNTIMES,
        "get_thread_runtime",
        &request,
    )
    .await
    {
        Ok(response) => response.runtime_id,
        Err(_) => stored_owner(host, session_id)
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| default_id(list)),
    }
}

pub(crate) fn default_id(list: &ListRuntimesRes) -> String {
    if list.default_runtime_id.is_empty() {
        list.runtimes
            .first()
            .map_or_else(|| DEFAULT_ID.to_owned(), |target| target.id.clone())
    } else {
        list.default_runtime_id.clone()
    }
}

pub(crate) fn resolve(list: &ListRuntimesRes, runtime_id: &str) -> RuntimeTarget {
    list.runtimes
        .iter()
        .find(|target| target.id == runtime_id)
        .cloned()
        .unwrap_or_else(|| RuntimeTarget {
            id: runtime_id.into(),
            label: runtime_id.into(),
            service: String::new(),
            plugin_id: String::new(),
            connection_id: None,
            enabled: false,
            readiness: RuntimeReadiness::Error,
            description: "Runtime unavailable".into(),
            icon: "server".into(),
            ..default_target()
        })
}

pub(crate) fn icon(target: &RuntimeTarget) -> &str {
    if target.icon.is_empty() {
        DEFAULT_ICON
    } else {
        target.icon.as_str()
    }
}

pub(crate) fn supports_remote_workspace(target: &RuntimeTarget) -> bool {
    target
        .capabilities
        .iter()
        .any(|cap| cap == CAPABILITY_REMOTE_WORKSPACE)
}

pub(crate) fn runtime_can_open(target: &RuntimeTarget, project: Option<&ProjectInfo>) -> bool {
    project.is_none_or(|project| {
        projects::is_local(project)
            || (target.enabled && projects::is_repo_only(project) && supports_remote_workspace(target))
    })
}

pub(crate) fn select_for_project(
    list: &ListRuntimesRes,
    project: Option<&ProjectInfo>,
) -> Option<RuntimeTarget> {
    let default = resolve(list, &default_id(list));
    if project.is_none_or(projects::is_local) {
        return Some(default);
    }
    list.runtimes
        .iter()
        .filter(|target| runtime_can_open(target, project))
        .min_by_key(|target| {
            (
                target.readiness != RuntimeReadiness::Ready,
                target.id != default.id,
            )
        })
        .cloned()
}

pub(crate) fn reconcile_for_project(view: &mut RuntimeView, project: Option<&ProjectInfo>) {
    if let Some(target) = select_for_project(&view.list, project) {
        view.active = target;
    }
}
