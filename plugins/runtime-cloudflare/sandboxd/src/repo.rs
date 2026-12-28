use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use base64::Engine as _;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::process::Command;

use crate::git_env::{self, HelperReq};
use crate::state::AppState;

type Error = (StatusCode, String);

#[derive(Debug, Deserialize)]
pub struct HydrateRepoReq {
    #[serde(default)]
    pub prerequisites: Vec<String>,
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
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub helper: Option<HelperReq>,
}

struct StageDir(std::path::PathBuf);

impl StageDir {
    fn create(base: &Path) -> std::io::Result<Self> {
        let mut bytes = [0_u8; 8];
        let _ = getrandom::fill(&mut bytes);
        let mut hex = String::with_capacity(16);
        for b in bytes {
            use std::fmt::Write;
            let _ = write!(hex, "{b:02x}");
        }
        let path = base.join(format!("nacho-clone-{}-{hex}", std::process::id()));
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for StageDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn validate_source(req: &HydrateRepoReq) -> Result<(), Error> {
    use nacho_contracts::exec::{hydration_branch, hydration_oid, hydration_remote};
    let urls = [
        req.remote_url.as_ref(),
        req.env.get("NACHO_GIT_REMOTE_URL"),
        req.env.get("NACHO_GIT_CANONICAL_URL"),
    ];
    if req.branch.as_deref().is_some_and(|s| !hydration_branch(s))
        || req.commit.as_deref().is_some_and(|s| !hydration_oid(s))
        || req.prerequisites.iter().any(|s| !hydration_oid(s))
        || urls.into_iter().flatten().any(|url| !hydration_remote(url))
    {
        return Err((StatusCode::BAD_REQUEST, "Invalid repository source".into()));
    }
    Ok(())
}

pub async fn hydrate_repo(
    State(state): State<AppState>,
    Json(req): Json<HydrateRepoReq>,
) -> Result<Json<Value>, Error> {
    validate_source(&req)?;
    git_env::validate_env(&req.env)
        .and_then(|_| git_env::validate_helper(req.helper.as_ref()))
        .and_then(|_| git_env::install_helper(req.helper.as_ref(), &req.env))
        .map_err(|err| (StatusCode::BAD_REQUEST, err))?;
    fs::create_dir_all(&state.workspace_dir)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let remote = non_empty(req.env.get("NACHO_GIT_REMOTE_URL").map(String::as_str))
        .or_else(|| non_empty(req.remote_url.as_deref()));
    let bundle = non_empty(req.bundle_base64.as_deref());
    if remote.is_none() && bundle.is_none() {
        return Ok(Json(json!({"hydrated": false})));
    }
    if state.workspace_dir.join(".git").exists() {
        configure_repo(&state.workspace_dir, remote, bundle.is_some(), &req, true)
            .await
            .map_err(|e| (StatusCode::UNPROCESSABLE_ENTITY, e))?;
        return Ok(Json(json!({"hydrated": false})));
    }
    let stage = StageDir::create(&state.tmp_dir)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let work = stage.path().join("repo");
    clone_with_retries(&work, bundle, remote, &req)
        .await
        .map_err(|e| (StatusCode::UNPROCESSABLE_ENTITY, e))?;
    configure_repo(&work, remote, bundle.is_some(), &req, false)
        .await
        .map_err(|e| (StatusCode::UNPROCESSABLE_ENTITY, e))?;
    move_entries(&work, &state.workspace_dir)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({"hydrated": true})))
}

fn non_empty(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

async fn run_git(
    dir: &Path,
    args: &[&str],
    env: &BTreeMap<String, String>,
) -> Result<String, String> {
    let mut cmd = Command::new("/usr/bin/git");
    #[cfg(test)]
    if let Some(base) = dir.ancestors().find(|d| d.join("bare.git").is_dir()) {
        cmd.args([
            "-c",
            &format!(
                "url.{}.insteadOf=https://fixture.test/repo.git",
                base.join("bare.git").display()
            ),
        ]);
    }
    cmd.args(args).current_dir(dir);
    git_env::apply_env(&mut cmd, env);
    let out = cmd.output().await.map_err(|e| format!("git failed: {e}"))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
}

async fn clone_with_retries(
    work: &Path,
    bundle: Option<&str>,
    remote: Option<&str>,
    req: &HydrateRepoReq,
) -> Result<(), String> {
    let mut last_err = String::new();
    for attempt in 1..=3_u64 {
        let _ = fs::remove_dir_all(work);
        fs::create_dir_all(work).map_err(|e| e.to_string())?;
        let res = clone_once(work, bundle, remote, req).await;
        match res {
            Ok(()) => return Ok(()),
            Err(err) => {
                last_err = err;
                if attempt < 3 {
                    tokio::time::sleep(Duration::from_secs(attempt)).await;
                }
            }
        }
    }
    Err(last_err)
}

async fn clone_once(
    work: &Path,
    bundle: Option<&str>,
    remote: Option<&str>,
    req: &HydrateRepoReq,
) -> Result<(), String> {
    if bundle.is_some() {
        return run_git(work, &["init", "-q"], &req.env).await.map(|_| ());
    }
    let remote = remote.ok_or_else(|| "missing remote url".to_owned())?;
    let branch = non_empty(req.branch.as_deref()).filter(|b| *b != "HEAD");
    if let Some(branch) = branch
        && run_git(
            work,
            &[
                "clone",
                "--depth",
                "50",
                "--no-tags",
                "--single-branch",
                "--branch",
                branch,
                "--",
                remote,
                ".",
            ],
            &req.env,
        )
        .await
        .is_ok()
    {
        return Ok(());
    }
    let _ = fs::remove_dir_all(work);
    fs::create_dir_all(work).map_err(|e| e.to_string())?;
    run_git(
        work,
        &["clone", "--depth", "50", "--no-tags", "--", remote, "."],
        &req.env,
    )
    .await
    .map(|_| ())
}

async fn configure_origin(
    work: &Path,
    origin: Option<&str>,
    from_bundle: bool,
    req: &HydrateRepoReq,
) -> Result<(), String> {
    if let Some(url) = origin {
        if run_git(work, &["remote", "get-url", "origin"], &req.env)
            .await
            .is_ok()
        {
            run_git(work, &["remote", "set-url", "--", "origin", url], &req.env).await?;
        } else {
            run_git(work, &["remote", "add", "--", "origin", url], &req.env).await?;
        }
    } else if from_bundle {
        let _ = run_git(work, &["remote", "remove", "origin"], &req.env).await;
    }
    Ok(())
}

async fn configure_repo(
    work: &Path,
    remote: Option<&str>,
    from_bundle: bool,
    req: &HydrateRepoReq,
    existing: bool,
) -> Result<(), String> {
    let origin = non_empty(req.env.get("NACHO_GIT_CANONICAL_URL").map(String::as_str)).or(remote);
    configure_origin(work, origin, from_bundle, req).await?;
    let mut pins = HydrationPins::new(work)?;
    for oid in &req.prerequisites {
        pins.pin(oid, req).await?;
    }
    if from_bundle {
        import_bundle(&mut pins, req).await?;
    }
    if existing
        && !from_bundle
        && origin.is_some()
        && non_empty(req.commit.as_deref()).is_none()
        && let Some(branch) = non_empty(req.branch.as_deref()).filter(|v| *v != "HEAD")
    {
        run_git(
            work,
            &[
                "fetch",
                "--depth",
                "50",
                "--no-tags",
                "--",
                "origin",
                &format!("refs/heads/{branch}"),
            ],
            &req.env,
        )
        .await?;
        run_git(
            work,
            &["checkout", "-B", branch, "FETCH_HEAD", "--"],
            &req.env,
        )
        .await?;
    } else {
        checkout_target(work, req).await?;
    }
    apply_patch(work, req).await?;
    ensure_defaults(work, &req.env).await
}

struct HydrationPins<'a> {
    work: &'a Path,
    prefix: String,
    oids: std::collections::BTreeSet<String>,
}

impl<'a> HydrationPins<'a> {
    fn new(work: &'a Path) -> Result<Self, String> {
        let nonce = getrandom::u64().map_err(|e| e.to_string())?;
        Ok(Self {
            work,
            prefix: format!("refs/nacho/hydrate/{nonce:016x}"),
            oids: Default::default(),
        })
    }

    async fn pin(&mut self, oid: &str, req: &HydrateRepoReq) -> Result<(), String> {
        if oid.len() != 40 || !oid.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("Invalid prerequisite".into());
        }
        if !self.oids.insert(oid.to_owned()) {
            return Ok(());
        }
        let name = format!("{}/{oid}", self.prefix);
        if run_git(self.work, &["cat-file", "-e", oid], &req.env)
            .await
            .is_ok()
        {
            run_git(
                self.work,
                &["update-ref", "--no-deref", &name, oid],
                &req.env,
            )
            .await?;
        } else {
            let spec = format!("{oid}:{name}");
            run_git(
                self.work,
                &["fetch", "--no-tags", "--", "origin", &spec],
                &req.env,
            )
            .await?;
        }
        Ok(())
    }
}

impl Drop for HydrationPins<'_> {
    fn drop(&mut self) {
        for oid in &self.oids {
            let name = format!("{}/{oid}", self.prefix);
            let _ = std::process::Command::new("/usr/bin/git")
                .current_dir(self.work)
                .args([
                    "-c",
                    "core.hooksPath=/dev/null",
                    "update-ref",
                    "--no-deref",
                    "-d",
                    &name,
                    oid,
                ])
                .status();
        }
    }
}

async fn import_bundle(pins: &mut HydrationPins<'_>, req: &HydrateRepoReq) -> Result<(), String> {
    let work = pins.work;
    let dir = StageDir::create(&std::env::temp_dir()).map_err(|e| e.to_string())?;
    let file = dir.path().join("repo.bundle");
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(req.bundle_base64.as_deref().unwrap_or_default().trim())
        .map_err(|e| e.to_string())?;
    for line in bytes.split(|&b| b == b'\n').take_while(|l| !l.is_empty()) {
        if let Some(prereq) = line.strip_prefix(b"-") {
            let oid = prereq.split(|&b| b == b' ').next().unwrap_or_default();
            pins.pin(std::str::from_utf8(oid).map_err(|e| e.to_string())?, req)
                .await?;
        }
    }
    fs::write(&file, bytes).map_err(|e| e.to_string())?;
    let heads = run_git(
        work,
        &["bundle", "unbundle", &file.to_string_lossy()],
        &req.env,
    )
    .await?;
    if non_empty(req.commit.as_deref()).is_none() {
        let reference = req
            .branch
            .as_ref()
            .filter(|b| !b.is_empty() && *b != "HEAD")
            .map_or_else(|| "HEAD".to_owned(), |b| format!("refs/heads/{b}"));
        let oid = heads
            .lines()
            .filter_map(|line| line.split_once(' '))
            .find(|(_, r)| *r == reference)
            .ok_or("Missing bundle ref")?
            .0;
        run_git(work, &["checkout", "--detach", oid, "--"], &req.env).await?;
        if reference != "HEAD" {
            run_git(work, &["update-ref", &reference, oid], &req.env).await?;
        }
    }
    Ok(())
}

async fn apply_patch(work: &Path, req: &HydrateRepoReq) -> Result<(), String> {
    let Some(patch) = req.patch.as_deref().filter(|s| !s.trim().is_empty()) else {
        return Ok(());
    };
    let dir = StageDir::create(&std::env::temp_dir()).map_err(|e| e.to_string())?;
    let path = dir.path().join("patch");
    fs::write(&path, patch).map_err(|e| e.to_string())?;
    let file = path.to_string_lossy();
    if run_git(work, &["apply", "--check", &file], &req.env)
        .await
        .is_ok()
    {
        run_git(work, &["apply", "--whitespace=nowarn", &file], &req.env).await?;
    } else {
        run_git(work, &["apply", "--reverse", "--check", &file], &req.env).await?;
    }
    Ok(())
}

async fn checkout_target(work: &Path, req: &HydrateRepoReq) -> Result<(), String> {
    let branch = non_empty(req.branch.as_deref()).filter(|b| *b != "HEAD");
    if let Some(commit) = non_empty(req.commit.as_deref()) {
        let spec = format!("{commit}^{{commit}}");
        if run_git(work, &["cat-file", "-e", &spec], &req.env)
            .await
            .is_err()
            && run_git(
                work,
                &[
                    "fetch",
                    "--depth",
                    "50",
                    "--no-tags",
                    "--",
                    "origin",
                    commit,
                ],
                &req.env,
            )
            .await
            .is_err()
        {
            run_git(
                work,
                &["fetch", "--no-tags", "--", "origin", commit],
                &req.env,
            )
            .await?;
        }
        if let Some(branch) = branch {
            run_git(work, &["checkout", "-B", branch, commit, "--"], &req.env).await?;
        } else {
            run_git(work, &["checkout", "--detach", commit, "--"], &req.env).await?;
        }
    } else if let Some(branch) = branch {
        run_git(work, &["checkout", branch, "--"], &req.env).await?;
    }
    Ok(())
}

async fn ensure_defaults(work: &Path, env: &BTreeMap<String, String>) -> Result<(), String> {
    let name = non_empty(env.get("NACHO_GIT_USER_NAME").map(String::as_str)).unwrap_or("Nacho");
    let email =
        non_empty(env.get("NACHO_GIT_USER_EMAIL").map(String::as_str)).unwrap_or("nacho@local");
    for (key, value) in [
        ("user.name", name),
        ("user.email", email),
        ("push.autoSetupRemote", "true"),
    ] {
        if run_git(work, &["config", "--get", key], env).await.is_err() {
            run_git(work, &["config", key, value], env).await?;
        }
    }
    if run_git(work, &["config", "--get", "remote.origin.url"], env)
        .await
        .is_ok()
        && let Ok(branch) = run_git(work, &["symbolic-ref", "--short", "HEAD"], env).await
    {
        let branch = branch.trim();
        if !branch.is_empty() {
            for (k, v) in [
                (format!("branch.{branch}.remote"), "origin".to_owned()),
                (
                    format!("branch.{branch}.merge"),
                    format!("refs/heads/{branch}"),
                ),
            ] {
                if run_git(work, &["config", "--get", &k], env).await.is_err() {
                    run_git(work, &["config", &k, &v], env).await?;
                }
            }
        }
    }
    Ok(())
}

fn move_entries(src: &Path, dst: &Path) -> std::io::Result<()> {
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let target = dst.join(entry.file_name());
        if target.symlink_metadata().is_ok() {
            continue;
        }
        if fs::rename(entry.path(), &target).is_err() {
            copy_recursive(&entry.path(), &target)?;
        }
    }
    Ok(())
}

fn copy_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    let meta = fs::symlink_metadata(src)?;
    if meta.file_type().is_symlink() {
        return std::os::unix::fs::symlink(fs::read_link(src)?, dst);
    }
    if meta.is_dir() {
        fs::create_dir_all(dst)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            copy_recursive(&entry.path(), &dst.join(entry.file_name()))?;
        }
        return Ok(());
    }
    fs::copy(src, dst)?;
    fs::set_permissions(dst, meta.permissions())
}
