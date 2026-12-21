use std::collections::BTreeMap;

use nacho_contracts::services;
use nacho_contracts::storage::{
    KvDeleteReq, KvEntry, KvGetReq, KvGetRes, KvListReq, KvListRes, KvPutReq,
};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::host::{Host, HostError, call_json, call_void, decode, encode};

pub(crate) const PROJECTS_NS: &str = "projects";
pub(crate) const SESSIONS_NS: &str = "project_sessions";
pub(crate) const SESSION_ROOTS_NS: &str = "project_session_roots";
pub(crate) const LIST_KEY: &str = "list";
pub(crate) const ACTIVE_KEY: &str = "active";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
pub(crate) struct StoredProject {
    pub id: String,
    pub name: String,
    pub root_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_url: Option<String>,
}

pub(crate) async fn load_projects<H: Host>(host: &H) -> Result<Vec<StoredProject>, HostError> {
    Ok(saved_projects(host).await?.unwrap_or_default())
}

pub(crate) async fn saved_projects<H: Host>(
    host: &H,
) -> Result<Option<Vec<StoredProject>>, HostError> {
    let Some(mut projects) = kv_get::<Vec<StoredProject>, _>(host, PROJECTS_NS, LIST_KEY).await?
    else {
        return Ok(None);
    };
    for project in &mut projects {
        project.remote_url = project
            .remote_url
            .as_deref()
            .and_then(crate::remotes::normalize_remote_url);
    }
    Ok(Some(projects))
}

pub(crate) async fn save_projects<H: Host>(
    host: &H,
    projects: &[StoredProject],
) -> Result<(), HostError> {
    kv_put(host, PROJECTS_NS, LIST_KEY, projects).await
}

pub(crate) async fn active_id<H: Host>(host: &H) -> Result<Option<String>, HostError> {
    kv_get(host, PROJECTS_NS, ACTIVE_KEY).await
}

pub(crate) async fn set_active<H: Host>(
    host: &H,
    project_id: Option<&str>,
) -> Result<(), HostError> {
    match project_id {
        Some(id) => kv_put(host, PROJECTS_NS, ACTIVE_KEY, &id).await,
        None => kv_delete(host, PROJECTS_NS, ACTIVE_KEY).await,
    }
}

pub(crate) async fn bind_session<H: Host>(
    host: &H,
    session_id: &str,
    project_id: &str,
) -> Result<(), HostError> {
    kv_put(host, SESSIONS_NS, session_id, &project_id).await
}

pub(crate) async fn session_binding<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<Option<String>, HostError> {
    kv_get(host, SESSIONS_NS, session_id).await
}

pub(crate) async fn set_session_root<H: Host>(
    host: &H,
    session_id: &str,
    root_path: Option<&str>,
) -> Result<(), HostError> {
    match root_path.map(str::trim).filter(|value| !value.is_empty()) {
        Some(path) => kv_put(host, SESSION_ROOTS_NS, session_id, &path).await,
        None => kv_delete(host, SESSION_ROOTS_NS, session_id).await,
    }
}

pub(crate) async fn session_root<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<Option<String>, HostError> {
    kv_get(host, SESSION_ROOTS_NS, session_id).await
}

pub(crate) async fn bindings<H: Host>(host: &H) -> Result<BTreeMap<String, String>, HostError> {
    let entries = kv_list(host, SESSIONS_NS, "").await?;
    let mut result = BTreeMap::new();
    for entry in entries {
        if let Ok(project_id) = serde_json::from_value::<String>(entry.value) {
            result.insert(entry.key, project_id);
        }
    }
    Ok(result)
}

async fn kv_get<T: DeserializeOwned, H: Host>(
    host: &H,
    namespace: &str,
    key: &str,
) -> Result<Option<T>, HostError> {
    let request = KvGetReq {
        namespace: namespace.to_owned(),
        key: key.to_owned(),
    };
    let response: KvGetRes = call_json(host, services::STORAGE, "kv_get", &request).await?;
    match response.value {
        Some(value) => decode(value).map(Some),
        None => Ok(None),
    }
}

async fn kv_put<H: Host, T: Serialize + ?Sized>(
    host: &H,
    namespace: &str,
    key: &str,
    value: &T,
) -> Result<(), HostError> {
    let encoded = encode(value)?;
    let request = KvPutReq {
        namespace: namespace.to_owned(),
        key: key.to_owned(),
        value: encoded,
    };
    call_void(host, services::STORAGE, "kv_put", &request).await
}

async fn kv_delete<H: Host>(host: &H, namespace: &str, key: &str) -> Result<(), HostError> {
    let request = KvDeleteReq {
        namespace: namespace.to_owned(),
        key: key.to_owned(),
    };
    call_void(host, services::STORAGE, "kv_delete", &request).await
}

async fn kv_list<H: Host>(
    host: &H,
    namespace: &str,
    prefix: &str,
) -> Result<Vec<KvEntry>, HostError> {
    let request = KvListReq {
        namespace: namespace.to_owned(),
        prefix: prefix.to_owned(),
    };
    let response: KvListRes = call_json(host, services::STORAGE, "kv_list", &request).await?;
    Ok(response.entries)
}
