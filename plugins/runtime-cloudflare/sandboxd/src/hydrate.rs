use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use tokio::process::Command;

use crate::state::{AppState, safe_rel_path};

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
}

#[derive(Debug, Deserialize)]
pub struct SyncReq {
    #[serde(default)]
    pub files: BTreeMap<String, String>,
    #[serde(default)]
    pub deleted_files: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct HydrateRes {
    pub ok: bool,
    pub hydrated: bool,
    pub files_written: usize,
    pub files_deleted: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

pub async fn hydrate(
    State(state): State<AppState>,
    Json(req): Json<HydrateReq>,
) -> Result<Json<HydrateRes>, (StatusCode, String)> {
    fs::create_dir_all(&state.workspace_dir).map_err(internal_err)?;
    let mut warning = None;
    if let Some(bundle) = req.bundle_base64.as_deref().filter(|s| !s.trim().is_empty()) {
        if let Err(err) = unpack_bundle(&state.workspace_dir, bundle, req.branch.as_deref(), req.commit.as_deref()).await {
            warning = Some(err);
        }
    } else if let Some(remote) = req.remote_url.as_deref().filter(|s| !s.trim().is_empty())
        && let Err(err) = clone_remote(&state.workspace_dir, remote, req.branch.as_deref(), req.commit.as_deref()).await
    {
        warning = Some(err);
    }
    if let Some(patch) = req.patch.as_deref().filter(|s| !s.trim().is_empty())
        && let Err(err) = apply_patch(&state.workspace_dir, patch).await
    {
        warning = Some(match warning {
            Some(prev) => format!("{prev}; {err}"),
            None => err,
        });
    }
    let (written, deleted) = apply_overlay(&state.workspace_dir, &req.files, &req.deleted_files)
        .map_err(internal_err)?;
    state.mark_hydrated().await;
    Ok(Json(HydrateRes {
        ok: true,
        hydrated: true,
        files_written: written,
        files_deleted: deleted,
        warning,
    }))
}

pub async fn sync(
    State(state): State<AppState>,
    Json(req): Json<SyncReq>,
) -> Result<Json<HydrateRes>, (StatusCode, String)> {
    fs::create_dir_all(&state.workspace_dir).map_err(internal_err)?;
    let (written, deleted) = apply_overlay(&state.workspace_dir, &req.files, &req.deleted_files)
        .map_err(internal_err)?;
    Ok(Json(HydrateRes {
        ok: true,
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

async fn unpack_bundle(
    root: &Path,
    bundle_b64: &str,
    branch: Option<&str>,
    commit: Option<&str>,
) -> Result<(), String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(bundle_b64.trim())
        .map_err(|e| format!("invalid git bundle base64: {e}"))?;
    let bundle_path = std::env::temp_dir().join("nacho-hydrate.bundle");
    fs::write(&bundle_path, bytes).map_err(|e| e.to_string())?;
    let bundle_str = bundle_path.to_string_lossy().into_owned();
    let res = if root.join(".git").exists() {
        run_git(root, &["fetch", &bundle_str, "--force"]).await
    } else {
        clear_workspace(root).map_err(|e| e.to_string())?;
        run_git(root, &["clone", &bundle_str, "."]).await
    };
    let _ = fs::remove_file(&bundle_path);
    res?;
    checkout_target(root, branch, commit).await
}

async fn clone_remote(
    root: &Path,
    remote_url: &str,
    branch: Option<&str>,
    commit: Option<&str>,
) -> Result<(), String> {
    if root.join(".git").exists() {
        run_git(root, &["fetch", "--depth=1", "origin"]).await?;
        return checkout_target(root, branch, commit).await;
    }
    clear_workspace(root).map_err(|e| e.to_string())?;
    let mut args = vec!["clone", "--depth=1"];
    if let Some(b) = branch.filter(|b| !b.is_empty() && *b != "HEAD") {
        args.push("--branch");
        args.push(b);
    }
    args.push(remote_url);
    args.push(".");
    run_git(root, &args).await?;
    checkout_target(root, None, commit).await
}

async fn checkout_target(
    root: &Path,
    branch: Option<&str>,
    commit: Option<&str>,
) -> Result<(), String> {
    if let Some(sha) = commit.filter(|s| !s.trim().is_empty())
        && run_git(root, &["checkout", "--force", sha]).await.is_ok()
    {
        return Ok(());
    }
    if let Some(b) = branch.filter(|s| !s.trim().is_empty() && *s != "HEAD") {
        let _ = run_git(root, &["checkout", "--force", b]).await;
    }
    Ok(())
}

async fn apply_patch(root: &Path, patch: &str) -> Result<(), String> {
    if !root.join(".git").exists() {
        return Ok(());
    }
    let patch_path = std::env::temp_dir().join("nacho-hydrate.patch");
    fs::write(&patch_path, patch).map_err(|e| e.to_string())?;
    let patch_str = patch_path.to_string_lossy().into_owned();
    let res = run_git(root, &["apply", "--whitespace=nowarn", &patch_str]).await;
    let _ = fs::remove_file(&patch_path);
    res
}

async fn run_git(cwd: &Path, args: &[&str]) -> Result<(), String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .await
        .map_err(|e| format!("git failed: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr);
        Err(format!("git {:?} failed: {}", args, stderr.trim()))
    }
}

fn internal_err(err: std::io::Error) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
}
