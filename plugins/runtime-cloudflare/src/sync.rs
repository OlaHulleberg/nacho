use std::collections::BTreeMap;

use nacho_contracts::exec::RepoHydration;
use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::projects::{
    GetSessionProjectReq, GitDiffRes, GitStatusRes, ListProjectsRes, LocalFsListReq,
    LocalFsListRes, LocalFsReadReq, LocalFsReadRes, LocalFsWriteReq, ProjectInfo,
    SessionProjectRes, ShellRunReq, ShellRunRes,
};
use nacho_contracts::runtime::{ComputeState, ComputeStatus, PullChangesRes};
use nacho_contracts::services;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::{CloudflareConfig, auth_headers, post_json, worker_endpoint};
use crate::host::{Host, HostError, call_json, call_void, join_all, join2};
use crate::manifest::NAMESPACE;
use crate::store;

const MAX_TOTAL_FILES: usize = 1_500;
const MAX_TOTAL_BYTES: usize = 16 * 1024 * 1024;
const MAX_SINGLE_FILE_BYTES: u64 = 256 * 1024;
const BATCH_MAX_FILES: usize = 300;
const BATCH_MAX_BYTES: usize = 2 * 1024 * 1024;
const READ_CONCURRENCY: usize = 64;
const UPLOAD_CONCURRENCY: usize = 8;
const MAX_BUNDLE_B64_BYTES: usize = 6 * 1024 * 1024;
const MAX_PATCH_BYTES: usize = 512 * 1024;
const GIT_TIMEOUT_MS: u64 = 25_000;

#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct RemoteChangesPayload {
    #[serde(default)]
    pub files: BTreeMap<String, String>,
    #[serde(default)]
    pub deleted_files: Vec<String>,
    #[serde(default)]
    pub status: GitStatusRes,
    #[serde(default)]
    pub diffs: BTreeMap<String, GitDiffRes>,
}

pub(crate) async fn sync_project_workspace<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session_id: &str,
) -> Result<(), HostError> {
    let Some(project) = active_project(host, session_id).await else {
        return Ok(());
    };
    let fp_key = format!("sync_fp:{session_id}");
    let current_fp = compute_repo_fingerprint(host, &project).await;
    if fingerprint_matches(host, &fp_key, current_fp.as_deref()).await {
        return Ok(());
    }
    if let Some(fp) = current_fp.as_deref()
        && try_restore_workspace_cache(host, config, session_id, fp).await?
    {
        save_fingerprint(host, &fp_key, Some(fp)).await;
        return Ok(());
    }
    sync_project_workspace_uncached(host, config, session_id, &project, current_fp.as_deref()).await
}

async fn sync_project_workspace_uncached<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session_id: &str,
    project: &ProjectInfo,
    current_fp: Option<&str>,
) -> Result<(), HostError> {
    let fp_key = format!("sync_fp:{session_id}");
    let marker_key = format!("synced:{session_id}");
    let has_prev_sync = store::get::<String, _>(host, NAMESPACE, &marker_key)
        .await
        .ok()
        .flatten()
        .is_some();
    if has_prev_sync {
        return sync_existing_workspace(host, config, session_id, project, current_fp).await;
    }
    let (hyd_res, files_res) = join2(
        push_hydration(host, config, session_id, project),
        async {
            let paths = collect_project_paths(host, project).await;
            push_file_batches(host, config, session_id, project, &paths).await
        },
    )
    .await;
    let commit = hyd_res?;
    if files_res? {
        let marker_val = format!("{}:{commit}", project.id);
        let _ = store::put(host, NAMESPACE, &marker_key, &marker_val).await;
        save_fingerprint(host, &fp_key, current_fp).await;
        if let Some(fp) = current_fp {
            save_workspace_cache(host, config, session_id, fp).await;
        }
    }
    Ok(())
}

async fn sync_existing_workspace<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session_id: &str,
    project: &ProjectInfo,
    current_fp: Option<&str>,
) -> Result<(), HostError> {
    let fp_key = format!("sync_fp:{session_id}");
    let marker_key = format!("synced:{session_id}");
    let commit = push_hydration(host, config, session_id, project).await?;
    let marker_val = format!("{}:{commit}", project.id);
    if marker_matches(host, &marker_key, &marker_val).await {
        sync_dirty_files(host, config, session_id, project).await?;
        save_fingerprint(host, &fp_key, current_fp).await;
        return Ok(());
    }
    let paths = collect_project_paths(host, project).await;
    if push_file_batches(host, config, session_id, project, &paths).await? {
        let _ = store::put(host, NAMESPACE, &marker_key, &marker_val).await;
        save_fingerprint(host, &fp_key, current_fp).await;
        if let Some(fp) = current_fp {
            save_workspace_cache(host, config, session_id, fp).await;
        }
    }
    Ok(())
}

async fn try_restore_workspace_cache<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session_id: &str,
    cache_key: &str,
) -> Result<bool, HostError> {
    let url = worker_endpoint(config, session_id, "workspace/restore-cache");
    let body = json!({ "cache_key": cache_key });
    match post_json::<_, _, Value>(host, config, &url, &body).await {
        Ok(val) => Ok(val.get("hit").and_then(Value::as_bool) == Some(true)),
        Err(err) if is_auth_error(&err) => Err(err),
        Err(_) => Ok(false),
    }
}

async fn save_workspace_cache<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session_id: &str,
    cache_key: &str,
) {
    let url = worker_endpoint(config, session_id, "workspace/save-cache");
    let body = json!({ "cache_key": cache_key });
    let _ = post_json::<_, _, Value>(host, config, &url, &body).await;
}

async fn push_hydration<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session_id: &str,
    project: &ProjectInfo,
) -> Result<String, HostError> {
    let Some(info) = collect_git_hydration(host, project).await else {
        return Ok("nogit".to_owned());
    };
    let url = worker_endpoint(config, session_id, "hydrate");
    if let Err(err) = post_json::<_, _, Value>(host, config, &url, &info).await
        && is_auth_error(&err)
    {
        return Err(err);
    }
    Ok(info.commit.unwrap_or_else(|| "nogit".to_owned()))
}

fn is_auth_error(err: &HostError) -> bool {
    err.code == "cloudflare_auth"
        || err.message.contains("status 401")
        || err.message.contains("status 403")
}

async fn fingerprint_matches<H: Host>(host: &H, key: &str, fp: Option<&str>) -> bool {
    let Some(fp) = fp else {
        return false;
    };
    marker_matches(host, key, fp).await
}

async fn marker_matches<H: Host>(host: &H, key: &str, expected: &str) -> bool {
    store::get::<String, _>(host, NAMESPACE, key)
        .await
        .ok()
        .flatten()
        .as_deref()
        == Some(expected)
}

async fn save_fingerprint<H: Host>(host: &H, key: &str, fp: Option<&str>) {
    if let Some(fp) = fp {
        let _ = store::put(host, NAMESPACE, key, &fp.to_owned()).await;
    }
}

async fn compute_repo_fingerprint<H: Host>(host: &H, project: &ProjectInfo) -> Option<String> {
    let raw = run_git(
        host,
        &project.root_path,
        "git rev-parse HEAD 2>/dev/null || exit 1; printf '\\n--\\n'; \
         git status --porcelain -uall 2>/dev/null; printf '\\n--\\n'; \
         git diff HEAD 2>/dev/null | git hash-object --stdin 2>/dev/null; printf '\\n--\\n'; \
         git ls-files --others --exclude-standard 2>/dev/null | git hash-object --stdin-paths 2>/dev/null || true",
    )
    .await
    .ok()?;
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in project.id.as_bytes().iter().chain(raw.as_bytes()) {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    Some(format!("{}:{hash:016x}", project.id))
}

async fn sync_dirty_files<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session_id: &str,
    project: &ProjectInfo,
) -> Result<(), HostError> {
    let Ok(out) = run_git(
        host,
        &project.root_path,
        "git status --porcelain -uall | awk '{print $NF}'",
    )
    .await
    else {
        return Ok(());
    };
    let dirty: Vec<String> = out
        .lines()
        .map(str::trim)
        .filter(|p| !p.is_empty() && is_syncable_path(p))
        .map(str::to_owned)
        .collect();
    if !dirty.is_empty() {
        let _ = push_file_batches(host, config, session_id, project, &dirty).await?;
    }
    Ok(())
}

const GIT_PROBE_DELIM: &str = "___NACHO_GIT_DELIM___";

async fn collect_git_hydration<H: Host>(
    host: &H,
    project: &ProjectInfo,
) -> Option<RepoHydration> {
    let root = &project.root_path;
    let probe_cmd = format!(
        "git rev-parse HEAD 2>/dev/null; printf '\\n{GIT_PROBE_DELIM}\\n'; \
         git rev-parse --abbrev-ref HEAD 2>/dev/null; printf '\\n{GIT_PROBE_DELIM}\\n'; \
         git remote get-url origin 2>/dev/null; printf '\\n{GIT_PROBE_DELIM}\\n'; \
         git rev-list --count @{{u}}..HEAD 2>/dev/null || echo 1; printf '\\n{GIT_PROBE_DELIM}\\n'; \
         git ls-files --others --exclude-standard 2>/dev/null; printf '\\n{GIT_PROBE_DELIM}\\n'; \
         git diff HEAD 2>/dev/null"
    );
    let raw = run_git(host, root, &probe_cmd).await.ok()?;
    let sep = format!("\n{GIT_PROBE_DELIM}\n");
    let mut parts = raw.split(&sep);
    let commit = parts.next()?.trim().to_owned();
    if commit.is_empty() {
        return None;
    }
    let branch = parts
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let remote_url = parts
        .next()
        .map(str::trim)
        .filter(|s| s.starts_with("https://") || s.starts_with("http://"))
        .map(str::to_owned);
    let ahead = parts
        .next()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(1);
    let untracked_raw = parts.next().unwrap_or_default();
    let patch_raw = parts.next().unwrap_or_default();
    let needs_bundle = remote_url.is_none() || ahead > 0;
    let bundle_base64 = if needs_bundle {
        create_git_bundle(host, root).await
    } else {
        None
    };
    let patch = (!patch_raw.is_empty() && patch_raw.len() <= MAX_PATCH_BYTES)
        .then(|| patch_raw.to_owned());
    let untracked_files = read_untracked_files(host, project, untracked_raw).await;
    Some(RepoHydration {
        remote_url,
        branch,
        commit: Some(commit),
        bundle_base64,
        patch,
        untracked_files,
    })
}

async fn create_git_bundle<H: Host>(host: &H, root: &str) -> Option<String> {
    let cmd = "tmp=$(mktemp) && git bundle create \"$tmp\" HEAD >/dev/null 2>&1 && base64 -w0 \"$tmp\"; code=$?; rm -f \"$tmp\"; exit $code";
    let encoded = run_git(host, root, cmd).await.ok()?;
    let trimmed = encoded.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_BUNDLE_B64_BYTES {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

async fn read_untracked_files<H: Host>(
    host: &H,
    project: &ProjectInfo,
    raw: &str,
) -> BTreeMap<String, String> {
    let paths: Vec<String> = raw
        .lines()
        .map(str::trim)
        .filter(|p| !p.is_empty() && is_syncable_path(p))
        .map(str::to_owned)
        .collect();
    let loaded = read_files_concurrent(host, &project.root_path, &paths).await;
    let mut out = BTreeMap::new();
    let mut bytes = 0_usize;
    for (path, content) in loaded {
        if content.len() as u64 > MAX_SINGLE_FILE_BYTES || bytes + content.len() > 256 * 1024 {
            continue;
        }
        bytes += content.len();
        out.insert(path, content);
    }
    out
}

async fn collect_project_paths<H: Host>(host: &H, project: &ProjectInfo) -> Vec<String> {
    if let Ok(raw) = run_git(
        host,
        &project.root_path,
        "git ls-files --cached --others --exclude-standard",
    )
    .await
    {
        let paths: Vec<String> = raw
            .lines()
            .map(str::trim)
            .filter(|p| !p.is_empty() && is_syncable_path(p))
            .take(MAX_TOTAL_FILES)
            .map(str::to_owned)
            .collect();
        if !paths.is_empty() {
            return paths;
        }
    }
    let list_req = LocalFsListReq {
        root: project.root_path.clone(),
        path: String::new(),
        limit: Some(MAX_TOTAL_FILES),
    };
    let Ok(listed) =
        call_json::<_, _, LocalFsListRes>(host, services::FS_LOCAL, "list", &list_req).await
    else {
        return Vec::new();
    };
    listed
        .entries
        .into_iter()
        .filter(|e| !e.is_dir && e.size_bytes <= MAX_SINGLE_FILE_BYTES && is_syncable_path(&e.path))
        .map(|e| e.path)
        .collect()
}

async fn read_files_concurrent<H: Host>(
    host: &H,
    root: &str,
    paths: &[String],
) -> Vec<(String, String)> {
    let mut out = Vec::with_capacity(paths.len());
    for chunk in paths.chunks(READ_CONCURRENCY) {
        let futs: Vec<_> = chunk
            .iter()
            .map(|path| async move {
                read_local_file(host, root, path)
                    .await
                    .map(|content| (path.clone(), content))
            })
            .collect();
        for item in join_all(futs).await.into_iter().flatten() {
            out.push(item);
        }
    }
    out
}

fn build_file_batches(files: Vec<(String, String)>) -> Vec<BTreeMap<String, String>> {
    let mut batches = Vec::new();
    let mut batch = BTreeMap::new();
    let mut batch_bytes = 0_usize;
    let mut total_bytes = 0_usize;
    for (path, content) in files {
        if content.len() as u64 > MAX_SINGLE_FILE_BYTES {
            continue;
        }
        if total_bytes + content.len() > MAX_TOTAL_BYTES {
            break;
        }
        if !batch.is_empty()
            && (batch.len() >= BATCH_MAX_FILES || batch_bytes + content.len() > BATCH_MAX_BYTES)
        {
            batches.push(std::mem::take(&mut batch));
            batch_bytes = 0;
        }
        batch_bytes += content.len();
        total_bytes += content.len();
        batch.insert(path, content);
    }
    if !batch.is_empty() {
        batches.push(batch);
    }
    batches
}

async fn push_file_batches<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session_id: &str,
    project: &ProjectInfo,
    paths: &[String],
) -> Result<bool, HostError> {
    if paths.is_empty() {
        return Ok(false);
    }
    let files = read_files_concurrent(host, &project.root_path, paths).await;
    let batches = build_file_batches(files);
    if batches.is_empty() {
        return Ok(false);
    }
    let url = worker_endpoint(config, session_id, "workspace");
    let mut pushed_any = false;
    for group in batches.chunks(UPLOAD_CONCURRENCY) {
        let futs: Vec<_> = group
            .iter()
            .map(|batch| {
                let body = json!({ "files": batch });
                let url_ref = &url;
                async move { post_json::<_, _, Value>(host, config, url_ref, &body).await }
            })
            .collect();
        for res in join_all(futs).await {
            match res {
                Ok(_) => pushed_any = true,
                Err(err) if is_auth_error(&err) => return Err(err),
                Err(_) => {}
            }
        }
    }
    Ok(pushed_any)
}

async fn read_local_file<H: Host>(host: &H, root: &str, path: &str) -> Option<String> {
    let req = LocalFsReadReq {
        root: root.to_owned(),
        path: path.to_owned(),
        start_line: None,
        end_line: None,
        full: true,
    };
    call_json::<_, _, LocalFsReadRes>(host, services::FS_LOCAL, "read", &req)
        .await
        .ok()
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
    let list: ListProjectsRes =
        call_json(host, services::PROJECTS, "list", &Value::Null)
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
        ".wasm", ".png", ".jpg", ".jpeg", ".gif", ".ico", ".sqlite", ".db", ".pdf", ".zip",
        ".tar", ".gz", ".rlib", ".so", ".dylib", ".dll", ".exe",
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
) -> RemoteChangesPayload {
    let url = worker_endpoint(config, session_id, "changes");
    get_json::<_, RemoteChangesPayload>(host, config, &url)
        .await
        .unwrap_or_default()
}

pub(crate) async fn remote_git_status<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session_id: &str,
) -> GitStatusRes {
    fetch_remote_changes(host, config, session_id).await.status
}

pub(crate) async fn remote_git_diff<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session_id: &str,
    path: Option<&str>,
) -> GitDiffRes {
    let Some(path) = path else {
        return GitDiffRes::default();
    };
    fetch_remote_changes(host, config, session_id)
        .await
        .diffs
        .remove(path)
        .unwrap_or_default()
}

pub(crate) async fn pull_changes<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session_id: &str,
) -> Result<PullChangesRes, HostError> {
    let Some(project) = active_project(host, session_id).await else {
        return Err(HostError::new(
            "no_project",
            "No active local project to pull cloud changes into",
        ));
    };
    let url = worker_endpoint(config, session_id, "changes");
    let payload: RemoteChangesPayload = get_json(host, config, &url).await?;
    let mut applied = Vec::new();
    for (path, content) in payload.files {
        if !is_safe_rel(&path) {
            continue;
        }
        let req = LocalFsWriteReq {
            root: project.root_path.clone(),
            path: path.clone(),
            content,
        };
        call_void(host, services::FS_LOCAL, "write", &req).await?;
        applied.push(path);
    }
    let mut deleted = Vec::new();
    for path in payload.deleted_files {
        if !is_safe_rel(&path) {
            continue;
        }
        let escaped = path.replace('\'', "'\\''");
        let cmd = format!("rm -f -- '{escaped}'");
        if run_git(host, &project.root_path, &cmd).await.is_ok() {
            deleted.push(path);
        }
    }
    let message = if applied.is_empty() && deleted.is_empty() {
        Some("Cloud workspace has no changes to pull.".to_owned())
    } else {
        Some(format!(
            "Pulled {} modified and {} deleted file(s) from cloud.",
            applied.len(),
            deleted.len()
        ))
    };
    Ok(PullChangesRes {
        applied_files: applied,
        deleted_files: deleted,
        message,
    })
}

fn is_safe_rel(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.starts_with('\\')
        && !path.split(['/', '\\']).any(|seg| seg == "..")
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
    if response.status >= 400 {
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
        async { post_json::<_, _, Value>(host, config, &pool_url, payload).await.is_ok() },
        async { post_json::<_, _, Value>(host, config, &sess_url, payload).await.is_ok() },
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
