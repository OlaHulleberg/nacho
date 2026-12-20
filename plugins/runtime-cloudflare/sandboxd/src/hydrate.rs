use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Output;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use tokio::process::Command;

use crate::git_env::{self, HelperReq};
use crate::state::{AppState, safe_rel_path};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);
const CLONE_DEPTH_ARG: &str = "--depth=50";

#[derive(Debug, Deserialize)]
pub struct HydrateReq {
    #[serde(default)]
    pub remote_url: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub commit: Option<String>,
    #[serde(default)]
    pub bundle_base64: Option<String>,
    #[serde(default)]
    pub patch: Option<String>,
    #[serde(default)]
    pub files: BTreeMap<String, String>,
    #[serde(default)]
    pub deleted_files: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub helper: Option<HelperReq>,
}

#[derive(Debug, Deserialize)]
pub struct SyncReq {
    #[serde(default)]
    pub files: BTreeMap<String, String>,
    #[serde(default)]
    pub deleted_files: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub helper: Option<HelperReq>,
}

#[derive(Debug, Serialize)]
pub struct HydrateRes {
    pub ok: bool,
    pub boot_id: String,
    pub hydrated: bool,
    pub files_written: usize,
    pub files_deleted: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

struct CheckoutCtx<'a> {
    root: &'a Path,
    branch: Option<&'a str>,
    commit: Option<&'a str>,
    origin_url: Option<&'a str>,
    env: &'a BTreeMap<String, String>,
}

fn temp_path(name: &str) -> std::path::PathBuf {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("nacho-{name}-{}-{seq}", std::process::id()))
}

fn validate_git_payload(
    env: &BTreeMap<String, String>,
    helper: Option<&HelperReq>,
) -> Result<(), String> {
    git_env::validate_env(env)?;
    git_env::validate_helper(helper)?;
    git_env::install_helper(helper, env)
}

pub async fn hydrate(
    State(state): State<AppState>,
    Json(req): Json<HydrateReq>,
) -> Result<(StatusCode, Json<HydrateRes>), (StatusCode, String)> {
    validate_git_payload(&req.env, req.helper.as_ref())
        .map_err(|err| (StatusCode::BAD_REQUEST, err))?;
    fs::create_dir_all(&state.workspace_dir).map_err(internal_err)?;
    let has_source = req
        .bundle_base64
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
        || req
            .remote_url
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
    let mut warning = None;
    if has_source
        && let Err(err) = hydrate_git_source(&state.workspace_dir, &req).await
    {
        return Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(HydrateRes {
                ok: false,
                boot_id: state.boot_id.clone(),
                hydrated: false,
                files_written: 0,
                files_deleted: 0,
                warning: Some(err),
            }),
        ));
    }
    if let Some(patch) = req.patch.as_deref().filter(|s| !s.trim().is_empty())
        && let Err(err) = apply_patch(&state.workspace_dir, patch, &req.env).await
    {
        append_warning(&mut warning, err);
    }
    let (written, deleted) = apply_overlay(&state.workspace_dir, &req.files, &req.deleted_files)
        .map_err(internal_err)?;
    let has_files = workspace_has_entries(&state.workspace_dir);
    if has_files && !state.workspace_dir.join(".git").exists() {
        let _ = init_baseline_git(&state.workspace_dir, req.branch.as_deref(), &req.env).await;
    }
    ensure_git_defaults(&state.workspace_dir, &req.env)
        .await
        .map_err(|err| (StatusCode::INTERNAL_SERVER_ERROR, err))?;
    state.mark_hydrated().await;
    Ok((
        StatusCode::OK,
        Json(HydrateRes {
            ok: true,
            boot_id: state.boot_id.clone(),
            hydrated: true,
            files_written: written,
            files_deleted: deleted,
            warning,
        }),
    ))
}

async fn hydrate_git_source(root: &Path, req: &HydrateReq) -> Result<(), String> {
    let mediated_remote = req
        .env
        .get("NACHO_GIT_REMOTE_URL")
        .map(String::as_str)
        .filter(|value| !value.trim().is_empty());
    let remote = mediated_remote.or(req.remote_url.as_deref());
    let origin = req
        .env
        .get("NACHO_GIT_CANONICAL_URL")
        .map(String::as_str)
        .filter(|value| !value.trim().is_empty())
        .or(remote);
    let ctx = CheckoutCtx {
        root,
        branch: req.branch.as_deref(),
        commit: req.commit.as_deref(),
        origin_url: origin,
        env: &req.env,
    };
    if let Some(bundle) = req.bundle_base64.as_deref().filter(|s| !s.trim().is_empty()) {
        return unpack_bundle(&ctx, bundle).await;
    }
    if let Some(remote) = remote.filter(|s| !s.trim().is_empty()) {
        return clone_remote(&ctx, remote).await;
    }
    Ok(())
}

fn append_warning(warning: &mut Option<String>, next: String) {
    *warning = Some(match warning.take() {
        Some(prev) => format!("{prev}; {next}"),
        None => next,
    });
}

fn workspace_has_entries(root: &Path) -> bool {
    fs::read_dir(root)
        .ok()
        .is_some_and(|mut entries| entries.next().is_some())
}

async fn init_baseline_git(
    root: &Path,
    branch: Option<&str>,
    env: &BTreeMap<String, String>,
) -> Result<(), String> {
    let target_branch = branch
        .map(str::trim)
        .filter(|b| !b.is_empty() && *b != "HEAD")
        .unwrap_or("main");
    run_git(root, &["init", "-q", "-b", target_branch], env).await?;
    ensure_git_defaults(root, env).await?;
    run_git(root, &["add", "-A"], env).await?;
    run_git(root, &["commit", "-q", "--allow-empty", "-m", "workspace baseline"], env).await
}

async fn git_config_has(root: &Path, key: &str, env: &BTreeMap<String, String>) -> bool {
    run_git(root, &["config", "--get", key], env)
        .await
        .is_ok()
}

async fn set_git_default(
    root: &Path,
    key: &str,
    value: &str,
    env: &BTreeMap<String, String>,
) -> Result<(), String> {
    if git_config_has(root, key, env).await {
        return Ok(());
    }
    run_git(root, &["config", key, value], env).await
}

async fn ensure_git_defaults(
    root: &Path,
    env: &BTreeMap<String, String>,
) -> Result<(), String> {
    if !root.join(".git").exists() {
        return Ok(());
    }
    for (key, value) in [
        ("user.name", "Nacho"),
        ("user.email", "nacho@local"),
        ("push.autoSetupRemote", "true"),
    ] {
        set_git_default(root, key, value, env).await?;
    }
    if !git_config_has(root, "remote.origin.url", env).await {
        return Ok(());
    }
    let Ok(branch) = git_stdout(root, &["symbolic-ref", "--short", "HEAD"], env).await else {
        return Ok(());
    };
    let branch = branch.trim();
    if branch.is_empty() {
        return Ok(());
    }
    let remote_key = format!("branch.{branch}.remote");
    let merge_key = format!("branch.{branch}.merge");
    set_git_default(root, &remote_key, "origin", env).await?;
    set_git_default(root, &merge_key, &format!("refs/heads/{branch}"), env).await
}

pub async fn sync(
    State(state): State<AppState>,
    Json(req): Json<SyncReq>,
) -> Result<Json<HydrateRes>, (StatusCode, String)> {
    validate_git_payload(&req.env, req.helper.as_ref())
        .map_err(|err| (StatusCode::BAD_REQUEST, err))?;
    fs::create_dir_all(&state.workspace_dir).map_err(internal_err)?;
    let (written, deleted) = apply_overlay(&state.workspace_dir, &req.files, &req.deleted_files)
        .map_err(internal_err)?;
    if written > 0 || deleted > 0 {
        state.refresh_baseline().await;
    }
    ensure_git_defaults(&state.workspace_dir, &req.env)
        .await
        .map_err(|err| (StatusCode::INTERNAL_SERVER_ERROR, err))?;
    Ok(Json(HydrateRes {
        ok: true,
        boot_id: state.boot_id.clone(),
        hydrated: state.is_hydrated().await,
        files_written: written,
        files_deleted: deleted,
        warning: None,
    }))
}

pub async fn reset(State(state): State<AppState>) -> Result<Json<HydrateRes>, (StatusCode, String)> {
    clear_workspace(&state.workspace_dir).map_err(internal_err)?;
    let mut guard = state.inner.write().await;
    guard.hydrated = false;
    guard.baseline_hashes.clear();
    Ok(Json(HydrateRes {
        ok: true,
        boot_id: state.boot_id.clone(),
        hydrated: false,
        files_written: 0,
        files_deleted: 0,
        warning: None,
    }))
}

fn clear_workspace(root: &Path) -> std::io::Result<()> {
    if !root.exists() {
        return fs::create_dir_all(root);
    }
    for entry in fs::read_dir(root)? {
        let path = entry?.path();
        if path.is_dir() {
            fs::remove_dir_all(&path)?;
        } else {
            fs::remove_file(&path)?;
        }
    }
    Ok(())
}

fn apply_overlay(
    root: &Path,
    files: &BTreeMap<String, String>,
    deleted_files: &[String],
) -> std::io::Result<(usize, usize)> {
    let mut written = 0;
    for (raw, content) in files {
        let Some(rel) = safe_rel_path(raw) else {
            continue;
        };
        let target = root.join(rel);
        if fs::read(&target)
            .ok()
            .is_some_and(|existing| existing == content.as_bytes())
        {
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(target, content)?;
        written += 1;
    }
    let mut deleted = 0;
    for raw in deleted_files {
        let Some(rel) = safe_rel_path(raw) else {
            continue;
        };
        let target = root.join(rel);
        if target.exists() {
            let _ = fs::remove_file(target);
            deleted += 1;
        }
    }
    Ok((written, deleted))
}

async fn set_origin(ctx: &CheckoutCtx<'_>, remote: &str) -> Result<(), String> {
    if get_origin(ctx).await.is_some() {
        run_git(ctx.root, &["remote", "set-url", "origin", remote], ctx.env).await?;
    } else {
        run_git(ctx.root, &["remote", "add", "origin", remote], ctx.env).await?;
    }
    let _ = run_git(
        ctx.root,
        &["config", "--unset-all", "remote.origin.pushurl"],
        ctx.env,
    )
    .await;
    Ok(())
}

async fn get_origin(ctx: &CheckoutCtx<'_>) -> Option<String> {
    git_stdout(ctx.root, &["remote", "get-url", "origin"], ctx.env)
        .await
        .ok()
}

async fn unpack_bundle(ctx: &CheckoutCtx<'_>, bundle_b64: &str) -> Result<(), String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(bundle_b64.trim())
        .map_err(|e| format!("invalid git bundle base64: {e}"))?;
    let bundle_path = temp_path("hydrate.bundle");
    fs::write(&bundle_path, bytes).map_err(|e| e.to_string())?;
    let bundle_str = bundle_path.to_string_lossy().into_owned();
    let res = if ctx.root.join(".git").exists() {
        run_git(ctx.root, &["fetch", &bundle_str, "--force"], ctx.env).await
    } else {
        clear_workspace(ctx.root).map_err(|e| e.to_string())?;
        run_git(ctx.root, &["clone", &bundle_str, "."], ctx.env).await
    };
    let _ = fs::remove_file(&bundle_path);
    res?;
    if let Some(origin) = ctx.origin_url.filter(|s| !s.trim().is_empty()) {
        set_origin(ctx, origin).await?;
    }
    checkout_target(ctx).await
}

async fn clone_remote(ctx: &CheckoutCtx<'_>, remote: &str) -> Result<(), String> {
    let origin_target = ctx.origin_url.unwrap_or(remote);
    if ctx.root.join(".git").exists() {
        let origin = get_origin(ctx).await;
        if origin.as_deref() != Some(origin_target) {
            set_origin(ctx, origin_target).await?;
        } else {
            let _ = run_git(
                ctx.root,
                &["config", "--unset-all", "remote.origin.pushurl"],
                ctx.env,
            )
            .await;
        }
        let _ = run_git(ctx.root, &["fetch", CLONE_DEPTH_ARG, "origin"], ctx.env).await;
        return checkout_target(ctx).await;
    }
    clear_workspace(ctx.root).map_err(|e| e.to_string())?;
    let mut args = vec!["clone", CLONE_DEPTH_ARG];
    if let Some(branch) = ctx.branch.filter(|b| !is_default_branch(b)) {
        args.push("--branch");
        args.push(branch);
    }
    args.push("--");
    args.push(remote);
    args.push(".");
    run_git(ctx.root, &args, ctx.env).await?;
    set_origin(ctx, origin_target).await?;
    checkout_target(ctx).await
}

fn is_default_branch(branch: &str) -> bool {
    let trimmed = branch.trim();
    trimmed.is_empty() || trimmed == "HEAD"
}

async fn ensure_commit(ctx: &CheckoutCtx<'_>, sha: &str) -> Result<(), String> {
    let verify = format!("{sha}^{{commit}}");
    if git_ok(ctx.root, &["rev-parse", "--verify", &verify], ctx.env).await {
        return Ok(());
    }
    let _ = run_git(ctx.root, &["fetch", "--depth=1", "origin", sha], ctx.env).await;
    if git_ok(ctx.root, &["rev-parse", "--verify", &verify], ctx.env).await {
        return Ok(());
    }
    let _ = run_git(ctx.root, &["fetch", "origin", sha], ctx.env).await;
    if git_ok(ctx.root, &["rev-parse", "--verify", &verify], ctx.env).await {
        return Ok(());
    }
    Err(format!("pinned commit {sha} is not available from origin"))
}

async fn checkout_target(ctx: &CheckoutCtx<'_>) -> Result<(), String> {
    if let Some(sha) = ctx.commit.map(str::trim).filter(|s| !s.is_empty()) {
        return checkout_commit(ctx, sha).await;
    }
    if let Some(branch) = ctx.branch.map(str::trim).filter(|b| !is_default_branch(b)) {
        run_git(ctx.root, &["checkout", "--force", branch], ctx.env).await?;
        let current = git_stdout(
            ctx.root,
            &["rev-parse", "--abbrev-ref", "HEAD"],
            ctx.env,
        )
        .await?;
        if current != branch {
            return Err(format!("checkout did not restore branch {branch}"));
        }
    }
    Ok(())
}

async fn checkout_commit(ctx: &CheckoutCtx<'_>, sha: &str) -> Result<(), String> {
    ensure_commit(ctx, sha).await?;
    if let Some(branch) = ctx.branch.map(str::trim).filter(|b| !is_default_branch(b)) {
        run_git(ctx.root, &["checkout", "--force", "-B", branch, sha], ctx.env).await?;
        let current = git_stdout(
            ctx.root,
            &["rev-parse", "--abbrev-ref", "HEAD"],
            ctx.env,
        )
        .await?;
        if current != branch {
            return Err(format!("checkout did not restore branch {branch}"));
        }
    } else {
        run_git(ctx.root, &["checkout", "--force", "--detach", sha], ctx.env).await?;
    }
    let head = git_stdout(ctx.root, &["rev-parse", "HEAD"], ctx.env).await?;
    if !head.eq_ignore_ascii_case(sha) {
        return Err(format!("checkout did not reach pinned commit {sha}"));
    }
    Ok(())
}

async fn apply_patch(
    root: &Path,
    patch: &str,
    env: &BTreeMap<String, String>,
) -> Result<(), String> {
    if !root.join(".git").exists() {
        return Ok(());
    }
    let patch_path = temp_path("hydrate.patch");
    fs::write(&patch_path, patch).map_err(|e| e.to_string())?;
    let patch_str = patch_path.to_string_lossy().into_owned();
    let res = run_git(
        root,
        &["apply", "--whitespace=nowarn", &patch_str],
        env,
    )
    .await;
    let _ = fs::remove_file(&patch_path);
    res
}

async fn git_output(
    cwd: &Path,
    args: &[&str],
    env: &BTreeMap<String, String>,
) -> Result<Output, String> {
    let mut command = Command::new("git");
    command.args(args).current_dir(cwd);
    git_env::apply_env(&mut command, env);
    command.output().await.map_err(|e| format!("git failed: {e}"))
}

async fn run_git(
    cwd: &Path,
    args: &[&str],
    env: &BTreeMap<String, String>,
) -> Result<(), String> {
    let out = git_output(cwd, args, env).await?;
    if out.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr);
        Err(format!("git {:?} failed: {}", args, stderr.trim()))
    }
}

async fn git_stdout(
    cwd: &Path,
    args: &[&str],
    env: &BTreeMap<String, String>,
) -> Result<String, String> {
    let out = git_output(cwd, args, env).await?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr);
        Err(format!("git {:?} failed: {}", args, stderr.trim()))
    }
}

async fn git_ok(cwd: &Path, args: &[&str], env: &BTreeMap<String, String>) -> bool {
    git_output(cwd, args, env)
        .await
        .is_ok_and(|out| out.status.success())
}

fn internal_err(err: std::io::Error) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
}
