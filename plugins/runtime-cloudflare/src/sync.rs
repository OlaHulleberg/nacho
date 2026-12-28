use std::collections::BTreeMap;

mod hydration;
mod pull;
pub(crate) use pull::pull_changes;
mod upload;
use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::projects::{
    GetSessionProjectReq, GitDiffRes, GitStatusRes, LocalFsReadReq, LocalFsReadRes,
    LocalFsWriteReq, ProjectInfo, SessionProjectRes, ShellRunReq, ShellRunRes,
    ShellRunWithLimitsReq,
};
use nacho_contracts::runtime::{ComputeState, ComputeStatus, PullChangesRes};
use nacho_contracts::services;
use serde::Deserialize;
use serde_json::json;
pub(crate) use upload::{migrate_initialized_markers, sync_project_workspace};

use crate::api::{
    CHANGES_TIMEOUT_MS, COMPUTE_STATUS_TIMEOUT_MS, CloudflareConfig, auth_headers, get_timeout_ms,
    post_json, worker_endpoint,
};
use crate::host::{Host, HostError, call_json, call_void, join_all};
use crate::manifest::NAMESPACE;
use crate::store;

const GIT_TIMEOUT_MS: u64 = 25_000;

#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct RemoteChangesPayload {
    #[serde(default)]
    next: Option<String>,
    #[serde(default)]
    cursor: Option<(u64, u64)>,
    #[serde(default)]
    full: bool,
    #[serde(default)]
    skipped: Vec<String>,
    #[serde(default)]
    pub files: BTreeMap<String, String>,
    #[serde(default)]
    pub deleted_files: Vec<String>,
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
    run_git_with_limit(host, root, command, None).await
}

async fn run_git_with_limit<H: Host>(
    host: &H,
    root: &str,
    command: &str,
    max_stdout_bytes: Option<usize>,
) -> Result<String, HostError> {
    let run = ShellRunReq {
        cwd: root.to_owned(),
        command: command.to_owned(),
        timeout_ms: Some(GIT_TIMEOUT_MS),
        session_id: None,
        stdin: None,
    };
    let req = ShellRunWithLimitsReq {
        run,
        max_stdout_bytes,
    };
    let res: ShellRunRes = call_json(host, services::SHELL_LOCAL, "run", &req).await?;
    if res.exit_code == 0 {
        Ok(res.stdout)
    } else {
        Err(HostError::new("git_failed", res.stderr))
    }
}

fn is_ephemeral_mount_path(root: &str) -> bool {
    root.split(['/', '\\'])
        .any(|part| part.starts_with(".mount_"))
}

pub(crate) async fn active_project<H: Host>(host: &H, session_id: &str) -> Option<ProjectInfo> {
    let req = GetSessionProjectReq {
        session_id: session_id.to_owned(),
    };
    let res: SessionProjectRes = call_json(host, services::PROJECTS, "get_session_project", &req)
        .await
        .ok()?;
    res.project.filter(|project| {
        let root = project.root_path.trim();
        !root.is_empty() && !is_ephemeral_mount_path(root)
    })
}

pub(crate) fn is_syncable_path(path: &str) -> bool {
    let skip_dirs = [
        ".nacho/",
        "target/",
        ".git/",
        "node_modules/",
        "build/",
        "dist/",
    ];
    if skip_dirs
        .iter()
        .any(|dir| path.starts_with(dir) || path.contains(&format!("/{dir}")))
    {
        return false;
    }
    let skip_exts = [
        "wasm", "png", "jpg", "jpeg", "gif", "ico", "sqlite", "db", "pdf", "zip", "tar", "gz",
        "rlib", "so", "dylib", "dll", "exe", "webp", "avif", "woff", "woff2", "ttf", "otf", "icns",
        "mp4", "mov", "mp3", "bin", "o", "a", "pyc", "svgz", "dmg", "appimage", "deb", "flatpak",
        "rpm", "msi", "bmp", "tiff", "webm", "wav", "ogg", "flac", "mkv", "avi", "jar", "class",
        "xz", "bz2", "zst", "7z", "rar",
    ];
    !path
        .rsplit_once('.')
        .is_some_and(|(_, suffix)| skip_exts.iter().any(|ext| suffix.eq_ignore_ascii_case(ext)))
}

pub(crate) async fn compute_status<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session_id: &str,
) -> ComputeStatus {
    let url = worker_endpoint(config, session_id, "compute/status");
    match get_json_with_timeout::<_, ComputeStatus>(
        host,
        config,
        &url,
        Some(COMPUTE_STATUS_TIMEOUT_MS),
    )
    .await
    {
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

#[derive(Debug, Clone, Default, Deserialize)]
struct RemoteStatusPayload {
    #[serde(default)]
    status: GitStatusRes,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct RemoteDiffsPayload {
    #[serde(default)]
    diffs: BTreeMap<String, GitDiffRes>,
}

fn encode_query_value(text: &str) -> String {
    text.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'/') {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

pub(crate) async fn fetch_remote_changes<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session_id: &str,
) -> Result<RemoteChangesPayload, HostError> {
    let key = format!("pull:{}", upload::key(config, session_id));
    let cursor: Option<(u64, u64)> = store::get(host, NAMESPACE, &key).await?;
    let mut url = worker_endpoint(config, session_id, "changes?view=journal");
    if let Some((epoch, seq)) = cursor {
        url.push_str(&format!("&epoch={epoch}&seq={seq}"));
    }
    let mut out = get_json_with_timeout::<_, RemoteChangesPayload>(
        host,
        config,
        &url,
        Some(CHANGES_TIMEOUT_MS),
    )
    .await?;
    while let Some(after) = out.next.take() {
        let page_url = format!("{url}&after={}", encode_query_value(&after));
        let page: RemoteChangesPayload =
            get_json_with_timeout(host, config, &page_url, Some(CHANGES_TIMEOUT_MS)).await?;
        if page.cursor != out.cursor || page.next.as_ref().is_some_and(|k| k <= &after) {
            return Err(HostError::new(
                "workspace_conflict",
                "Workspace changed during pull",
            ));
        }
        out.files.extend(page.files);
        out.deleted_files.extend(page.deleted_files);
        out.skipped.extend(page.skipped);
        out.next = page.next;
    }
    Ok(out)
}

pub(crate) async fn remote_git_status<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session_id: &str,
) -> Result<GitStatusRes, HostError> {
    let url = worker_endpoint(config, session_id, "changes?view=status");
    let payload: RemoteStatusPayload =
        get_json_with_timeout(host, config, &url, Some(CHANGES_TIMEOUT_MS)).await?;
    Ok(payload.status)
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
    let endpoint = format!("changes?view=diff&path={}", encode_query_value(path));
    let url = worker_endpoint(config, session_id, &endpoint);
    let mut payload: RemoteDiffsPayload =
        get_json_with_timeout(host, config, &url, Some(CHANGES_TIMEOUT_MS)).await?;
    Ok(payload.diffs.remove(path).unwrap_or_default())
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
    get_json_with_timeout(host, config, url, get_timeout_ms(url)).await
}

pub(crate) async fn get_json_with_timeout<H, Res>(
    host: &H,
    config: &CloudflareConfig,
    url: &str,
    timeout_ms: Option<u64>,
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
        timeout_ms,
    };
    let response: HttpResponse = call_json(host, services::HTTP, "request", &req).await?;
    crate::api::report_http_status(host, config, response.status).await;
    if !(200..300).contains(&response.status) {
        return Err(HostError::new(
            "cloudflare_http",
            format!("GET {url} returned status {}", response.status),
        ));
    }
    serde_json::from_str(&response.body)
        .map_err(|error| HostError::new("cloudflare_decode", error.to_string()))
}
