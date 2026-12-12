use std::collections::BTreeMap;

mod hydration;
mod pull;
pub(crate) use pull::pull_changes;
mod upload;
use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::projects::{
    GetSessionProjectReq, GitDiffRes, GitStatusRes, ListProjectsRes, LocalFsReadReq,
    LocalFsReadRes, LocalFsWriteReq, ProjectInfo, SessionProjectRes, ShellRunReq, ShellRunRes,
};
use nacho_contracts::runtime::{ComputeState, ComputeStatus, PullChangesRes};
use nacho_contracts::services;
use serde::Deserialize;
use serde_json::{Value, json};
pub(crate) use upload::sync_project_workspace;

use crate::api::{CloudflareConfig, auth_headers, post_json, worker_endpoint};
use crate::host::{Host, HostError, call_json, call_void, join_all, join2};
use crate::manifest::NAMESPACE;
use crate::store;

const GIT_TIMEOUT_MS: u64 = 25_000;

#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct RemoteChangesPayload {
    #[serde(default)]
    revision: Option<String>,
    #[serde(default)]
    conflicts: Vec<String>,
    #[serde(default)]
    bases: BTreeMap<String, Option<crate::workspace::Stamp>>,
    #[serde(default)]
    pub files: BTreeMap<String, String>,
    #[serde(default)]
    pub deleted_files: Vec<String>,
    #[serde(default)]
    pub status: GitStatusRes,
    #[serde(default)]
    pub diffs: BTreeMap<String, GitDiffRes>,
}

async fn marker_matches<H: Host>(host: &H, key: &str, expected: &str) -> bool {
    store::get::<String, _>(host, NAMESPACE, key)
        .await
        .ok()
        .flatten()
        .as_deref()
        == Some(expected)
}

async fn read_local_file<H: Host>(host: &H, root: &str, path: &str) -> Result<String, HostError> {
    let req = LocalFsReadReq {
        root: root.to_owned(),
        path: path.to_owned(),
        start_line: None,
        end_line: None,
        full: true,
    };
    call_json::<_, _, LocalFsReadRes>(host, services::FS_LOCAL, "read", &req)
        .await
        .map(|res| res.content)
}

async fn run_git<H: Host>(host: &H, root: &str, command: &str) -> Result<String, HostError> {
    let req = ShellRunReq {
        cwd: root.to_owned(),
        command: command.to_owned(),
        timeout_ms: Some(GIT_TIMEOUT_MS),
        session_id: None,
        stdin: None,
    };
    let res: ShellRunRes = call_json(host, services::SHELL_LOCAL, "run", &req).await?;
    if res.exit_code == 0 {
        Ok(res.stdout)
    } else {
        Err(HostError::new("git_failed", res.stderr))
    }
}

pub(crate) async fn active_project<H: Host>(host: &H, session_id: &str) -> Option<ProjectInfo> {
    let req = GetSessionProjectReq {
        session_id: session_id.to_owned(),
    };
    if let Ok(res) =
        call_json::<_, _, SessionProjectRes>(host, services::PROJECTS, "get_session_project", &req)
            .await
    {
        return res.project;
    }
    let list: ListProjectsRes = call_json(host, services::PROJECTS, "list", &Value::Null)
        .await
        .ok()?;
    let active_id = list.active_project_id.as_deref()?;
    list.projects.into_iter().find(|p| p.id == active_id)
}

pub(crate) fn is_syncable_path(path: &str) -> bool {
    let skip_dirs = ["target/", ".git/", "node_modules/", "build/", "dist/"];
    if skip_dirs
        .iter()
        .any(|dir| path.starts_with(dir) || path.contains(&format!("/{dir}")))
    {
        return false;
    }
    let skip_exts = [
        ".wasm", ".png", ".jpg", ".jpeg", ".gif", ".ico", ".sqlite", ".db", ".pdf", ".zip", ".tar",
        ".gz", ".rlib", ".so", ".dylib", ".dll", ".exe",
    ];
    !skip_exts.iter().any(|ext| path.ends_with(ext))
}

pub(crate) async fn compute_status<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session_id: &str,
) -> ComputeStatus {
    let url = worker_endpoint(config, session_id, "compute/status");
    match get_json::<_, ComputeStatus>(host, config, &url).await {
        Ok(status) => status,
        Err(_) => ComputeStatus {
            session_id: session_id.to_owned(),
            runtime_id: "cloudflare".to_owned(),
            state: ComputeState::IsolateOnly,
            tier: Some("isolate".to_owned()),
            instance_size: None,
            detail: None,
            can_sleep: false,
            can_pull_changes: false,
        },
    }
}

pub(crate) async fn sleep_compute<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session_id: &str,
) -> Result<ComputeStatus, HostError> {
    let url = worker_endpoint(config, session_id, "compute/sleep");
    post_json(host, config, &url, &json!({})).await
}

pub(crate) async fn fetch_remote_changes<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session_id: &str,
) -> Result<RemoteChangesPayload, HostError> {
    let url = worker_endpoint(config, session_id, "changes");
    get_json::<_, RemoteChangesPayload>(host, config, &url).await
}

pub(crate) async fn remote_git_status<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session_id: &str,
) -> Result<GitStatusRes, HostError> {
    Ok(fetch_remote_changes(host, config, session_id).await?.status)
}

pub(crate) async fn remote_git_diff<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session_id: &str,
    path: Option<&str>,
) -> Result<GitDiffRes, HostError> {
    let Some(path) = path else {
        return Ok(GitDiffRes::default());
    };
    Ok(fetch_remote_changes(host, config, session_id)
        .await?
        .diffs
        .remove(path)
        .unwrap_or_default())
}

pub(crate) async fn get_json<H, Res>(
    host: &H,
    config: &CloudflareConfig,
    url: &str,
) -> Result<Res, HostError>
where
    H: Host,
    Res: serde::de::DeserializeOwned,
{
    let req = HttpRequest {
        method: "GET".to_owned(),
        url: url.to_owned(),
        headers: auth_headers(config),
        body: None,
        timeout_ms: None,
    };
    let response: HttpResponse = call_json(host, services::HTTP, "request", &req).await?;
    if !(200..300).contains(&response.status) {
        return Err(HostError::new(
            "cloudflare_http",
            format!("GET {url} returned status {}", response.status),
        ));
    }
    serde_json::from_str(&response.body)
        .map_err(|error| HostError::new("cloudflare_decode", error.to_string()))
}

const SANDBOX_POOL_OBJECT: &str = "sandbox-pool";

fn payload_fingerprint(payload: &Value) -> String {
    let bytes = serde_json::to_vec(payload).unwrap_or_default();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

struct PoolSyncTarget<'a> {
    service: &'a str,
    prefix: &'a str,
}

async fn sync_pool_and_session<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session_id: &str,
    target: PoolSyncTarget<'_>,
    payload: &Value,
) {
    let fp = payload_fingerprint(payload);
    let pool_key = format!("{}:v4:{}", target.prefix, config.worker_url);
    let sess_key = format!("{}:v4:{}:{session_id}", target.prefix, config.worker_url);
    let action = format!("service/{}/import_sync", target.service);
    let sess_url = worker_endpoint(config, session_id, &action);
    if marker_matches(host, &pool_key, &fp).await {
        let prev_sess = store::get::<String, _>(host, NAMESPACE, &sess_key)
            .await
            .ok()
            .flatten();
        match prev_sess.as_deref() {
            None => {
                let _ = store::put(host, NAMESPACE, &sess_key, &fp).await;
            }
            Some(prev) if prev == fp => {}
            Some(_) => {
                if post_json::<_, _, Value>(host, config, &sess_url, payload)
                    .await
                    .is_ok()
                {
                    let _ = store::put(host, NAMESPACE, &sess_key, &fp).await;
                }
            }
        }
        return;
    }
    let pool_url = worker_endpoint(config, SANDBOX_POOL_OBJECT, &action);
    let (pool_ok, sess_ok) = join2(
        async {
            post_json::<_, _, Value>(host, config, &pool_url, payload)
                .await
                .is_ok()
        },
        async {
            post_json::<_, _, Value>(host, config, &sess_url, payload)
                .await
                .is_ok()
        },
    )
    .await;
    if pool_ok {
        let _ = store::put(host, NAMESPACE, &pool_key, &fp).await;
    }
    if sess_ok {
        let _ = store::put(host, NAMESPACE, &sess_key, &fp).await;
    }
}

pub(crate) async fn push_sandbox_pool<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session_id: &str,
) {
    let Ok(payload) =
        call_json::<_, _, Value>(host, services::SANDBOXES, "export_sync", &Value::Null).await
    else {
        return;
    };
    if payload.is_null() {
        return;
    }
    let target = PoolSyncTarget {
        service: services::SANDBOXES,
        prefix: "pool_sync_fp",
    };
    sync_pool_and_session(host, config, session_id, target, &payload).await;
}

pub(crate) async fn pull_sandbox_pool<H: Host>(host: &H, config: &CloudflareConfig) {
    let action = format!("service/{}/export_sync", services::SANDBOXES);
    let pool_url = worker_endpoint(config, SANDBOX_POOL_OBJECT, &action);
    let Ok(payload) = post_json::<_, _, Value>(host, config, &pool_url, &Value::Null).await else {
        return;
    };
    if payload.is_null() {
        return;
    }
    let _ = call_void(host, services::SANDBOXES, "import_sync", &payload).await;
}

pub(crate) async fn push_acp_remote<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session_id: &str,
) {
    let Ok(mut payload) =
        call_json::<_, _, Value>(host, services::ACP_REMOTE, "export_sync", &Value::Null).await
    else {
        return;
    };
    if payload.is_null() {
        return;
    }
    if let Some(cfg_obj) = payload.get_mut("config").and_then(Value::as_object_mut) {
        let missing_base = cfg_obj
            .get("mcp_public_base_url")
            .and_then(Value::as_str)
            .is_none_or(|s| s.trim().is_empty());
        if missing_base && !config.worker_url.trim().is_empty() {
            cfg_obj.insert(
                "mcp_public_base_url".to_owned(),
                Value::String(config.worker_url.trim_end_matches('/').to_owned()),
            );
        }
    }
    let target = PoolSyncTarget {
        service: services::ACP_REMOTE,
        prefix: "acp_pool_sync_fp",
    };
    sync_pool_and_session(host, config, session_id, target, &payload).await;
}
