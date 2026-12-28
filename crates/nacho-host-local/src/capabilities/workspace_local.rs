#[path = "workspace_bytes.rs"]
mod binary;
#[path = "workspace_copy.rs"]
mod copy;

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nacho_contracts::projects::{
    GitChangedFile, GitDiffReq, GitDiffRes, GitIsAncestorReq, GitPushExactReq, GitPushExactRes,
    GitRefShaReq, GitStatusReq, GitStatusRes, GitWorktreeAddReq, GitWorktreeAddRes,
    GitWorktreeRemoveReq, LocalFileEntry, LocalFsDeleteReq, LocalFsEditReq, LocalFsFullReadRes,
    LocalFsListReq, LocalFsListRes, LocalFsMutation, LocalFsReadReq, LocalFsReadRes,
    LocalFsSearchReq, LocalFsSearchRes, LocalFsWriteReq, SearchHit, ShellCancelReq, ShellRunReq,
    ShellRunRes, ShellRunWithLimitsReq,
};
use nacho_contracts::tools::CancelTurnReq;
use nacho_contracts::ui::{DiffLine, DiffLineKind};
use nacho_contracts::{services, topics};
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use tokio::process::Command;
use tokio::sync::{Notify, watch};

const PLUGIN_ID: &str = "nacho.host.workspace-local";
const DEFAULT_LIST_LIMIT: usize = 200;
const DEFAULT_SEARCH_LIMIT: usize = 60;
const MAX_OUTPUT_BYTES: usize = 64 * 1024;
const DEFAULT_TIMEOUT_MS: u64 = 30_000;
use nacho_contracts::exec::MAX_COMMAND_TIMEOUT_MS as MAX_TIMEOUT_MS;
const GIT_CACHE_TTL: Duration = Duration::from_secs(5);
const SKIP_DIRS: [&str; 6] = [
    ".git",
    "target",
    "node_modules",
    ".next",
    "dist",
    ".wrangler",
];

type ShellHandle = (u64, watch::Sender<bool>);

struct GitCacheEntry {
    status: GitStatusRes,
    updated_at: Instant,
    refreshing: bool,
}

type GitCacheMap = Arc<Mutex<HashMap<String, GitCacheEntry>>>;
type InFlightGitMap = Mutex<HashMap<String, Arc<Notify>>>;

pub struct LocalWorkspacePlugin {
    git_cache: GitCacheMap,
    git_inflight: InFlightGitMap,
    active_shells: Mutex<HashMap<String, Vec<ShellHandle>>>,
    next_shell_id: AtomicU64,
    ctx: Mutex<Option<Context>>,
}

impl LocalWorkspacePlugin {
    pub fn new() -> Self {
        Self {
            git_cache: Arc::new(Mutex::new(HashMap::new())),
            git_inflight: Mutex::new(HashMap::new()),
            active_shells: Mutex::new(HashMap::new()),
            next_shell_id: AtomicU64::new(1),
            ctx: Mutex::new(None),
        }
    }

    fn context(&self) -> Option<Context> {
        self.ctx.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn register_shell(&self, session_id: Option<&str>) -> (u64, watch::Receiver<bool>) {
        let id = self.next_shell_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = watch::channel(false);
        if let Some(sid) = session_id.filter(|value| !value.trim().is_empty()) {
            self.active_shells
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entry(sid.to_owned())
                .or_default()
                .push((id, tx));
        }
        (id, rx)
    }

    fn unregister_shell(&self, session_id: Option<&str>, shell_id: u64) {
        let Some(sid) = session_id.filter(|value| !value.trim().is_empty()) else {
            return;
        };
        let mut guard = self.active_shells.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entries) = guard.get_mut(sid) {
            entries.retain(|(id, _)| *id != shell_id);
            if entries.is_empty() {
                guard.remove(sid);
            }
        }
    }

    fn cancel_session_shells(&self, session_id: &str) -> usize {
        let entries = self
            .active_shells
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(session_id)
            .unwrap_or_default();
        let count = entries.len();
        for (_, tx) in entries {
            let _ = tx.send(true);
        }
        count
    }

    fn take_cached_git_status(&self, root: &str) -> Option<(GitStatusRes, bool)> {
        let mut guard = self.git_cache.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.get_mut(root)?;
        let stale = entry.updated_at.elapsed() >= GIT_CACHE_TTL;
        let should_refresh = stale && !entry.refreshing;
        if should_refresh {
            entry.refreshing = true;
        }
        Some((entry.status.clone(), should_refresh))
    }

    fn store_git_status(&self, root: String, status: GitStatusRes) {
        self.git_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                root,
                GitCacheEntry {
                    status,
                    updated_at: Instant::now(),
                    refreshing: false,
                },
            );
    }

    fn invalidate_git_cache(&self, root: &str) {
        let roots: Vec<String> = {
            let mut guard = self.git_cache.lock().unwrap_or_else(|e| e.into_inner());
            let mut to_refresh = Vec::new();
            let expired = Instant::now()
                .checked_sub(GIT_CACHE_TTL)
                .unwrap_or_else(Instant::now);
            for (key, entry) in guard.iter_mut() {
                if root.trim().is_empty() || key == root {
                    entry.updated_at = expired;
                    if !entry.refreshing {
                        entry.refreshing = true;
                        to_refresh.push(key.clone());
                    }
                }
            }
            to_refresh
        };
        for target in roots {
            self.spawn_git_refresh(target);
        }
    }

    fn spawn_git_refresh(&self, root: String) {
        let cache = Arc::clone(&self.git_cache);
        let ctx = self.context();
        tokio::spawn(async move {
            let fresh = compute_git_status(&root).await;
            let changed = {
                let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
                let changed = guard
                    .get(&root)
                    .is_none_or(|existing| existing.status != fresh);
                guard.insert(
                    root,
                    GitCacheEntry {
                        status: fresh,
                        updated_at: Instant::now(),
                        refreshing: false,
                    },
                );
                changed
            };
            if changed
                && let Some(ctx) = ctx
                && let Ok(payload) = Payload::json(&serde_json::json!({ "kind": "git_status" }))
            {
                let _ = ctx.emit(topics::UI_UPDATED, payload).await;
            }
        });
    }
}

impl Default for LocalWorkspacePlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginInstance for LocalWorkspacePlugin {
    fn icon(&self) -> Option<&'static str> {
        Some(include_str!("icons/workspace_local.svg"))
    }

    fn describe(&self) -> Manifest {
        Manifest {
            id: PLUGIN_ID.to_owned(),
            version: "0.1.0".to_owned(),
            provides: vec![
                services::FS_LOCAL.to_owned(),
                services::SHELL_LOCAL.to_owned(),
                services::GIT_LOCAL.to_owned(),
            ],
            requires: Vec::new(),
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            for service in self.describe().provides {
                ctx.provide_service(service)?;
            }
            ctx.subscribe(topics::AGENT_CANCEL_REQUESTED)?;
            *self.ctx.lock().unwrap_or_else(|e| e.into_inner()) = Some(ctx);
            Ok(())
        })
    }

    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            self.ctx.lock().unwrap_or_else(|e| e.into_inner()).take();
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            match service {
                services::FS_LOCAL if method == "copy_bytes" => {
                    tokio::task::spawn_blocking(move || copy::run(input))
                        .await
                        .map_err(|e| KernelError::plugin("fs_io", e.to_string()))?
                }
                services::FS_LOCAL => self.dispatch_fs(method, input).await,
                services::SHELL_LOCAL => self.dispatch_shell(method, input).await,
                services::GIT_LOCAL => self.dispatch_git(method, input).await,
                _ => Err(KernelError::ServiceNotFound(service.to_owned())),
            }
        })
    }

    fn on_event<'a>(
        &'a self,
        topic: &'a str,
        data: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            if topic == topics::AGENT_CANCEL_REQUESTED {
                let request: CancelTurnReq = data.parse_json()?;
                self.cancel_session_shells(&request.session_id);
            }
            Ok(())
        })
    }
}

impl LocalWorkspacePlugin {
    async fn dispatch_fs(&self, method: &str, input: Payload) -> Result<Payload, KernelError> {
        match method {
            "read" => fs_read(input.parse_json()?),
            "read_bytes" => binary::read(input.parse_json()?),
            "write" => {
                let LocalFsMutation {
                    file: req,
                    expected_sha256,
                    expected_absent,
                }: LocalFsMutation<LocalFsWriteReq> = input.parse_json()?;
                let root = req.root.clone();
                let target = resolve_scoped(&req.root, &req.path)?;
                let _guard = lock_target(&target).await;
                check_hash(&target, expected_sha256.as_deref(), expected_absent)?;
                let res = fs_write(req)?;
                self.invalidate_git_cache(&root);
                Ok(res)
            }
            "edit" => {
                let LocalFsMutation {
                    file: req,
                    expected_sha256,
                    expected_absent,
                }: LocalFsMutation<LocalFsEditReq> = input.parse_json()?;
                let root = req.root.clone();
                let target = resolve_scoped(&req.root, &req.path)?;
                let _guard = lock_target(&target).await;
                check_hash(&target, expected_sha256.as_deref(), expected_absent)?;
                let res = fs_edit(req)?;
                self.invalidate_git_cache(&root);
                Ok(res)
            }
            "delete" => {
                let req: LocalFsMutation<LocalFsDeleteReq> = input.parse_json()?;
                let target = resolve_scoped(&req.file.root, &req.file.path)?;
                let _guard = lock_target(&target).await;
                check_hash(&target, req.expected_sha256.as_deref(), req.expected_absent)?;
                if !req.expected_absent {
                    fs::remove_file(target).map_err(io_err)?;
                    self.invalidate_git_cache(&req.file.root);
                }
                Payload::json(&serde_json::json!({"ok":true}))
            }
            "list" => fs_list(input.parse_json()?),
            "search" => fs_search(input.parse_json()?),
            other => Err(KernelError::plugin(
                "unknown_method",
                format!("unknown fs method: {other}"),
            )),
        }
    }

    async fn dispatch_shell(&self, method: &str, input: Payload) -> Result<Payload, KernelError> {
        match method {
            "run" => {
                let ShellRunWithLimitsReq {
                    run: req,
                    max_stdout_bytes,
                } = input.parse_json()?;
                let cwd = req.cwd.clone();
                let read_only = is_read_only_shell(&req.command);
                let session = req.session_id.clone();
                let (shell_id, rx) = self.register_shell(session.as_deref());
                let res = shell_run(req, rx, max_stdout_bytes).await;
                self.unregister_shell(session.as_deref(), shell_id);
                if !read_only {
                    self.invalidate_git_cache(&cwd);
                }
                res
            }
            "cancel_session" => {
                let req: ShellCancelReq = input.parse_json()?;
                let killed = self.cancel_session_shells(&req.session_id);
                Payload::json(&serde_json::json!({ "cancelled": killed }))
            }
            other => Err(KernelError::plugin(
                "unknown_method",
                format!("unknown shell method: {other}"),
            )),
        }
    }

    async fn dispatch_git(&self, method: &str, input: Payload) -> Result<Payload, KernelError> {
        match method {
            "origin_url" => {
                let req: GitStatusReq = input.parse_json()?;
                let url = run_git(&req.root, &["remote", "get-url", "origin"]).await;
                Payload::json(&url.as_deref().map(str::trim))
            }
            "status" => self.git_status(input.parse_json()?).await,
            "ref_sha" => {
                let req: GitRefShaReq = input.parse_json()?;
                let sha = run_git(
                    &req.root,
                    &["rev-parse", "--verify", "--end-of-options", &req.reference],
                )
                .await
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty());
                Payload::json(&sha)
            }
            "is_ancestor" => {
                let req: GitIsAncestorReq = input.parse_json()?;
                let ancestor = run_git(
                    &req.root,
                    &[
                        "merge-base",
                        "--is-ancestor",
                        "--end-of-options",
                        &req.ancestor,
                        &req.descendant,
                    ],
                )
                .await
                .is_some();
                Payload::json(&ancestor)
            }
            "push_exact" => git_push_exact(input.parse_json()?).await,
            "diff" => git_diff(input.parse_json()?).await,
            "worktree_add" => git_worktree_add(input.parse_json()?).await,
            "worktree_remove" => git_worktree_remove(input.parse_json()?).await,
            other => Err(KernelError::plugin(
                "unknown_method",
                format!("unknown git method: {other}"),
            )),
        }
    }

    async fn git_status(&self, req: GitStatusReq) -> Result<Payload, KernelError> {
        if let Some((cached, should_refresh)) = self.take_cached_git_status(&req.root) {
            if should_refresh {
                self.spawn_git_refresh(req.root);
            }
            return Payload::json(&cached);
        }
        let existing_wait = {
            let mut inflight = self.git_inflight.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(notify) = inflight.get(&req.root) {
                Some(Arc::clone(notify))
            } else {
                inflight.insert(req.root.clone(), Arc::new(Notify::new()));
                None
            }
        };
        if let Some(notify) = existing_wait {
            notify.notified().await;
            if let Some((cached, _)) = self.take_cached_git_status(&req.root) {
                return Payload::json(&cached);
            }
        }
        let status = compute_git_status(&req.root).await;
        self.store_git_status(req.root.clone(), status.clone());
        if let Some(notify) = self
            .git_inflight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&req.root)
        {
            notify.notify_waiters();
        }
        Payload::json(&status)
    }
}

fn is_read_only_shell(command: &str) -> bool {
    let trimmed = command.trim();
    const PREFIXES: [&str; 6] = [
        "git status",
        "git rev-parse",
        "git diff",
        "git ls-files",
        "git remote",
        "git rev-list",
    ];
    PREFIXES.iter().any(|prefix| trimmed.starts_with(prefix))
}

fn resolve_scoped(root: &str, rel: &str) -> Result<PathBuf, KernelError> {
    let base = PathBuf::from(root);
    if !base.is_dir() {
        return Err(KernelError::plugin(
            "fs",
            format!("workspace directory not found: {root}"),
        ));
    }
    if matches!(rel, "" | "." | "./" | "/workspace" | "/home/user/workspace") {
        return Ok(base);
    }
    let clean = nacho_contracts::workspace::normalize_workspace_path(rel)
        .ok_or_else(|| KernelError::plugin("invalid_path", rel))?;
    Ok(base.join(clean))
}

const MAX_FULL_READ_BYTES: usize = 1_536 * 1024;

fn fs_read(req: LocalFsReadReq) -> Result<Payload, KernelError> {
    let target = resolve_scoped(&req.root, &req.path)?;
    let full = req.full && req.start_line.is_none() && req.end_line.is_none();
    let too_large = || {
        KernelError::plugin(
            "file_too_large",
            format!("{} exceeds {MAX_FULL_READ_BYTES} bytes", req.path),
        )
    };
    if full {
        use std::io::Read;
        let file = fs::File::open(&target).map_err(io_err)?;
        let metadata = file.metadata().map_err(io_err)?;
        if metadata.len() > MAX_FULL_READ_BYTES as u64 {
            return Err(too_large());
        }
        let mut content = String::new();
        file.take(MAX_FULL_READ_BYTES as u64 + 1)
            .read_to_string(&mut content)
            .map_err(io_err)?;
        if content.len() > MAX_FULL_READ_BYTES {
            return Err(too_large());
        }
        #[cfg(unix)]
        let mode = Some(std::os::unix::fs::MetadataExt::mode(&metadata));
        #[cfg(not(unix))]
        let mode = None;
        return Payload::json(&LocalFsFullReadRes {
            file: LocalFsReadRes {
                total_lines: content.lines().count() as u32,
                content,
            },
            mode,
        });
    }
    let raw = fs::read_to_string(&target).map_err(io_err)?;
    let total_lines = raw.lines().count() as u32;
    let all_lines: Vec<&str> = raw.lines().collect();
    let start = req.start_line.unwrap_or(1).max(1) as usize - 1;
    let end = req
        .end_line
        .map(|line| (line as usize).min(all_lines.len()))
        .unwrap_or(all_lines.len());
    let content = if start >= end {
        String::new()
    } else {
        all_lines[start..end].join("\n")
    };
    Payload::json(&LocalFsReadRes {
        content: truncate_text(&content, MAX_OUTPUT_BYTES),
        total_lines,
    })
}

async fn lock_target(target: &Path) -> tokio::sync::OwnedMutexGuard<()> {
    type Locks = HashMap<PathBuf, std::sync::Weak<tokio::sync::Mutex<()>>>;
    static LOCKS: std::sync::LazyLock<Mutex<Locks>> = std::sync::LazyLock::new(Mutex::default);
    let lock = {
        let mut paths = LOCKS.lock().unwrap_or_else(|e| e.into_inner());
        paths.retain(|_, value| value.strong_count() > 0);
        let slot = paths.entry(target.to_owned()).or_default();
        slot.upgrade().unwrap_or_else(|| {
            let lock = Arc::new(tokio::sync::Mutex::new(()));
            *slot = Arc::downgrade(&lock);
            lock
        })
    };
    lock.lock_owned().await
}

fn check_hash(path: &Path, expected: Option<&str>, absent: bool) -> Result<(), KernelError> {
    use sha2::{Digest, Sha256};
    let conflict = || KernelError::plugin("workspace_conflict", "File changed since read");
    if absent
        && (expected.is_some()
            || !matches!(path.symlink_metadata(), Err(e) if e.kind()==std::io::ErrorKind::NotFound))
    {
        return Err(conflict());
    }
    if let Some(expected) = expected {
        let bytes = fs::read(path).map_err(|_| conflict())?;
        let actual = Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        if actual != expected {
            return Err(conflict());
        }
    }
    Ok(())
}

fn atomic_write(target: &Path, data: &str) -> std::io::Result<()> {
    use std::io::Write;
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let tmp = target.with_file_name(format!(
        ".nacho-{}-{}.tmp",
        std::process::id(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = fs::File::create_new(&tmp)?;
    let result = (|| {
        if let Ok(meta) = target.metadata() {
            file.set_permissions(meta.permissions())?;
        }
        file.write_all(data.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, target)
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

fn fs_write(req: LocalFsWriteReq) -> Result<Payload, KernelError> {
    let target = resolve_scoped(&req.root, &req.path)?;
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(io_err)?;
    }
    atomic_write(&target, &req.content).map_err(io_err)?;
    Payload::json(&serde_json::json!({ "ok": true, "path": req.path }))
}

fn fs_edit(req: LocalFsEditReq) -> Result<Payload, KernelError> {
    let target = resolve_scoped(&req.root, &req.path)?;
    let existing = fs::read_to_string(&target).map_err(io_err)?;
    if !existing.contains(&req.old_text) {
        return Err(KernelError::plugin(
            "edit_mismatch",
            format!("old_text not found in {}", req.path),
        ));
    }
    let updated = existing.replacen(&req.old_text, &req.new_text, 1);
    atomic_write(&target, &updated).map_err(io_err)?;
    let additions = req.new_text.lines().count() as u32;
    let deletions = req.old_text.lines().count() as u32;
    Payload::json(&serde_json::json!({
        "ok": true,
        "path": req.path,
        "additions": additions,
        "deletions": deletions,
    }))
}

fn fs_list(req: LocalFsListReq) -> Result<Payload, KernelError> {
    let root = PathBuf::from(&req.root);
    let start = resolve_scoped(&req.root, &req.path)?;
    let limit = req.limit.unwrap_or(DEFAULT_LIST_LIMIT);
    let mut entries = Vec::new();
    walk_entries(&root, &start, limit, &mut entries);
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    Payload::json(&LocalFsListRes { entries })
}

fn walk_entries(root: &Path, dir: &Path, limit: usize, out: &mut Vec<LocalFileEntry>) {
    if out.len() >= limit {
        return;
    }
    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = read_dir.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    for path in paths {
        if out.len() >= limit {
            break;
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if SKIP_DIRS.contains(&name) {
            continue;
        }
        let is_dir = path.is_dir();
        if is_dir {
            walk_entries(root, &path, limit, out);
        } else if let Ok(rel) = path.strip_prefix(root) {
            let size_bytes = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            out.push(LocalFileEntry {
                path: rel.to_string_lossy().replace('\\', "/"),
                size_bytes,
                is_dir: false,
            });
        }
    }
}

fn fs_search(req: LocalFsSearchReq) -> Result<Payload, KernelError> {
    let root = PathBuf::from(&req.root);
    let start = resolve_scoped(&req.root, &req.path)?;
    let limit = req.limit.unwrap_or(DEFAULT_SEARCH_LIMIT);
    let needle = req.query.to_lowercase();
    if needle.is_empty() {
        return Payload::json(&LocalFsSearchRes { hits: Vec::new() });
    }
    let mut files = Vec::new();
    walk_entries(&root, &start, 600, &mut files);
    let mut hits = Vec::new();
    for entry in files {
        if hits.len() >= limit || entry.size_bytes > 512 * 1024 {
            continue;
        }
        let Ok(content) = fs::read_to_string(root.join(&entry.path)) else {
            continue;
        };
        collect_file_hits(&entry.path, &content, &needle, limit, &mut hits);
    }
    Payload::json(&LocalFsSearchRes { hits })
}

fn collect_file_hits(
    path: &str,
    content: &str,
    needle: &str,
    limit: usize,
    hits: &mut Vec<SearchHit>,
) {
    for (idx, line) in content.lines().enumerate() {
        if hits.len() >= limit {
            break;
        }
        if line.to_lowercase().contains(needle) {
            hits.push(SearchHit {
                path: path.to_owned(),
                line_no: idx as u32 + 1,
                line: line.trim().chars().take(180).collect(),
            });
        }
    }
}

fn spawn_shell_child(req: &ShellRunReq) -> Result<tokio::process::Child, KernelError> {
    let mut cmd = Command::new("bash");
    cmd.arg("-lc")
        .arg(&req.command)
        .stdin(if req.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    cmd.process_group(0);
    if !req.cwd.trim().is_empty() && Path::new(&req.cwd).is_dir() {
        cmd.current_dir(&req.cwd);
    }
    let mut child = cmd.spawn().map_err(io_err)?;
    if let Some(input) = req.stdin.clone()
        && let Some(mut stdin) = child.stdin.take()
    {
        tokio::spawn(async move {
            use tokio::io::AsyncWriteExt as _;
            let _ = stdin.write_all(input.as_bytes()).await;
            let _ = stdin.shutdown().await;
        });
    }
    Ok(child)
}

async fn shell_run(
    req: ShellRunReq,
    mut cancel_rx: watch::Receiver<bool>,
    max_stdout_bytes: Option<usize>,
) -> Result<Payload, KernelError> {
    let timeout_ms = req
        .timeout_ms
        .unwrap_or(DEFAULT_TIMEOUT_MS)
        .clamp(500, MAX_TIMEOUT_MS);
    let mut child = spawn_shell_child(&req)?;
    let pid = child.id();
    let stdout_limit = max_stdout_bytes
        .unwrap_or(MAX_OUTPUT_BYTES)
        .min(2 * 1024 * 1024);
    let out_task = spawn_pipe_reader(child.stdout.take(), stdout_limit);
    let err_task = spawn_pipe_reader(child.stderr.take(), MAX_OUTPUT_BYTES);
    let sleep = tokio::time::sleep(Duration::from_millis(timeout_ms));
    tokio::pin!(sleep);
    tokio::select! {
        status = child.wait() => {
            let status = status.map_err(io_err)?;
            let stdout = join_pipe_reader(out_task).await;
            let stderr = join_pipe_reader(err_task).await;
            Payload::json(&ShellRunRes {
                stdout,
                stderr,
                exit_code: status.code().unwrap_or(1),
            })
        }
        _ = &mut sleep => {
            terminate_process_group(pid, &mut child).await;
            Err(KernelError::plugin(
                "shell_timeout",
                format!("command timed out after {timeout_ms}ms"),
            ))
        }
        _ = wait_cancelled(&mut cancel_rx) => {
            terminate_process_group(pid, &mut child).await;
            Payload::json(&ShellRunRes {
                stdout: String::new(),
                stderr: "Command cancelled.".to_owned(),
                exit_code: 130,
            })
        }
    }
}

fn spawn_pipe_reader<R>(pipe: Option<R>, limit: usize) -> tokio::task::JoinHandle<String>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        use tokio::io::AsyncReadExt;
        let Some(mut reader) = pipe else {
            return String::new();
        };
        let mut buf = Vec::new();
        let _ = reader.read_to_end(&mut buf).await;
        truncate_text(&String::from_utf8_lossy(&buf), limit)
    })
}

async fn join_pipe_reader(handle: tokio::task::JoinHandle<String>) -> String {
    handle.await.unwrap_or_default()
}

async fn wait_cancelled(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
    std::future::pending::<()>().await;
}

async fn terminate_process_group(pid: Option<u32>, child: &mut tokio::process::Child) {
    #[cfg(unix)]
    if let Some(pgid) = pid
        .and_then(|pid| libc::pid_t::try_from(pid).ok())
        .filter(|pgid| *pgid > 1)
    {
        signal_process_group(pgid, libc::SIGTERM);
        if tokio::time::timeout(Duration::from_millis(250), child.wait())
            .await
            .is_ok()
        {
            return;
        }
        signal_process_group(pgid, libc::SIGKILL);
    }
    #[cfg(not(unix))]
    let _ = pid;
    let _ = child.kill().await;
    let _ = child.wait().await;
}

#[cfg(unix)]
#[expect(
    unsafe_code,
    reason = "killpg takes the validated positive child process group ID"
)]
fn signal_process_group(pgid: libc::pid_t, signal: libc::c_int) {
    let _ = unsafe { libc::killpg(pgid, signal) };
}

async fn git_worktree_add(req: GitWorktreeAddReq) -> Result<Payload, KernelError> {
    if !Path::new(&req.root).is_dir() {
        return Err(KernelError::plugin(
            "git",
            format!("repo root not found: {}", req.root),
        ));
    }
    if let Some(parent) = Path::new(&req.path).parent() {
        fs::create_dir_all(parent).map_err(io_err)?;
    }
    let output = Command::new("git")
        .args(["worktree", "add", "-b", &req.branch, &req.path, "HEAD"])
        .current_dir(&req.root)
        .output()
        .await
        .map_err(io_err)?;
    if !output.status.success() {
        let msg = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(KernelError::plugin("git_worktree", msg));
    }
    Payload::json(&GitWorktreeAddRes {
        path: req.path,
        branch: req.branch,
    })
}

async fn git_worktree_remove(req: GitWorktreeRemoveReq) -> Result<Payload, KernelError> {
    if Path::new(&req.root).is_dir() {
        let _ = Command::new("git")
            .args(["worktree", "remove", "--force", &req.path])
            .current_dir(&req.root)
            .output()
            .await;
        if let Some(branch) = req.branch.as_deref().filter(|b| !b.is_empty()) {
            let _ = Command::new("git")
                .args(["branch", "-D", branch])
                .current_dir(&req.root)
                .output()
                .await;
        }
    }
    Payload::json(&serde_json::json!({ "removed": true }))
}

async fn compute_git_status(root: &str) -> GitStatusRes {
    let (porcelain_opt, numstat_opt) = tokio::join!(
        run_git(root, &["status", "--porcelain=v1", "-b"]),
        run_git(root, &["diff", "--numstat"]),
    );
    let Some(porcelain) = porcelain_opt else {
        return GitStatusRes::default();
    };
    let (branch, body) = split_porcelain_branch(&porcelain);
    let stats = parse_numstat(numstat_opt.as_deref().unwrap_or_default());
    let files = parse_porcelain(body, &stats);
    let total_additions = files.iter().map(|f| f.additions).sum();
    let total_deletions = files.iter().map(|f| f.deletions).sum();
    GitStatusRes {
        is_repo: true,
        branch,
        files,
        total_additions,
        total_deletions,
    }
}

fn split_porcelain_branch(raw: &str) -> (Option<String>, &str) {
    let Some((first, rest)) = raw.split_once('\n') else {
        if let Some(header) = raw.strip_prefix("## ") {
            return (parse_branch_header(header), "");
        }
        return (None, raw);
    };
    if let Some(header) = first.strip_prefix("## ") {
        (parse_branch_header(header), rest)
    } else {
        (None, raw)
    }
}

fn parse_branch_header(header: &str) -> Option<String> {
    let trimmed = header.trim();
    if trimmed.is_empty() || trimmed.starts_with("HEAD (") {
        return None;
    }
    let clean = trimmed
        .strip_prefix("No commits yet on ")
        .or_else(|| trimmed.strip_prefix("Initial commit on "))
        .unwrap_or(trimmed);
    let name = clean.split("...").next().unwrap_or(clean).trim();
    (!name.is_empty()).then(|| name.to_owned())
}

const PUSH_TIMEOUT_MS: u64 = 120_000;

async fn git_push_exact(req: GitPushExactReq) -> Result<Payload, KernelError> {
    validate_push_request(&req)?;
    let root = req.root.trim();
    if !Path::new(root).is_dir() {
        return Err(KernelError::plugin(
            "git",
            format!("repo root not found: {root}"),
        ));
    }
    let remote = req.remote.trim();
    let push_urls = resolve_push_urls(root, remote).await?;
    if push_urls
        .iter()
        .any(|url| !same_repo_url(url, &req.remote_url))
    {
        return Err(KernelError::plugin(
            "push_remote_mismatch",
            "The repository's effective push URL does not match the reviewed repository URL.",
        ));
    }
    check_push_commit(root, &req.source_oid).await?;
    let output = run_git_push(root, remote, &req).await?;
    let effective_url = push_urls.first().cloned().unwrap_or_default();
    Payload::json(&GitPushExactRes {
        remote_url: effective_url,
        stdout: truncate_text(&String::from_utf8_lossy(&output.stdout), MAX_OUTPUT_BYTES),
        stderr: truncate_text(&String::from_utf8_lossy(&output.stderr), MAX_OUTPUT_BYTES),
        exit_code: output.status.code().unwrap_or(1),
    })
}

async fn run_git_push(
    root: &str,
    remote: &str,
    req: &GitPushExactReq,
) -> Result<std::process::Output, KernelError> {
    let dest = req
        .refspec
        .split_once(':')
        .map(|(_, dest)| dest)
        .unwrap_or_default();
    let expected_old = req
        .expected_old_oid
        .as_deref()
        .filter(|sha| !sha.bytes().all(|byte| byte == b'0'))
        .unwrap_or_default();
    let lease = format!("--force-with-lease={dest}:{expected_old}");
    let timeout_ms = req
        .timeout_ms
        .unwrap_or(PUSH_TIMEOUT_MS)
        .clamp(1_000, MAX_TIMEOUT_MS);
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(root)
        .args(["push", "--porcelain"])
        .arg(remote)
        .arg(&req.refspec)
        .arg(&lease)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    tokio::time::timeout(Duration::from_millis(timeout_ms), cmd.output())
        .await
        .map_err(|_| {
            KernelError::plugin(
                "git_push_timeout",
                format!("git push timed out after {timeout_ms}ms"),
            )
        })?
        .map_err(io_err)
}

fn validate_push_request(req: &GitPushExactReq) -> Result<(), KernelError> {
    if req.root.trim().is_empty() {
        return Err(push_invalid("root must not be empty"));
    }
    let remote = req.remote.trim();
    if remote.is_empty()
        || remote.starts_with('-')
        || remote
            .chars()
            .any(|character| character.is_control() || character.is_whitespace())
    {
        return Err(push_invalid("invalid git remote name"));
    }
    validate_push_oid(&req.source_oid, "source OID")?;
    if let Some(expected) = req.expected_old_oid.as_deref() {
        validate_push_oid(expected, "expected old OID")?;
    }
    let (source, dest) = req
        .refspec
        .split_once(':')
        .ok_or_else(|| push_invalid("refspec must be <source>:<destination>"))?;
    if dest.contains(':') || source != req.source_oid {
        return Err(push_invalid("refspec must push the exact source OID"));
    }
    validate_push_branch(dest)?;
    if normalize_repo_url(&req.remote_url).is_none() {
        return Err(push_invalid("invalid reviewed repository URL"));
    }
    Ok(())
}

fn validate_push_oid(raw: &str, label: &str) -> Result<(), KernelError> {
    let valid = raw.len() == 40
        && raw
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    if valid {
        Ok(())
    } else {
        Err(push_invalid(&format!(
            "{label} must be a 40-character lowercase hex SHA"
        )))
    }
}

fn validate_push_branch(reference: &str) -> Result<(), KernelError> {
    let Some(branch) = reference.strip_prefix("refs/heads/") else {
        return Err(push_invalid("destination must be a branch ref"));
    };
    let invalid = branch.is_empty()
        || branch.starts_with('/')
        || branch.ends_with('/')
        || branch == "@"
        || branch.contains("..")
        || branch.contains("//")
        || branch.contains("@{")
        || branch.ends_with('.')
        || branch.chars().any(|character| {
            character.is_control()
                || character.is_whitespace()
                || matches!(character, '~' | '^' | ':' | '?' | '*' | '[' | '\\')
        })
        || branch
            .split('/')
            .any(|segment| segment.starts_with('.') || segment.ends_with(".lock"));
    if invalid {
        Err(push_invalid(&format!("invalid branch ref `{reference}`")))
    } else {
        Ok(())
    }
}

fn push_invalid(message: &str) -> KernelError {
    KernelError::plugin("invalid_argument", message)
}

async fn resolve_push_urls(root: &str, remote: &str) -> Result<Vec<String>, KernelError> {
    let output = Command::new("git")
        .args(["-C", root, "remote", "get-url", "--push", "--all", remote])
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(io_err)?;
    if !output.status.success() {
        return Err(KernelError::plugin(
            "push_remote_not_found",
            format!("could not resolve the push URL for remote `{remote}`"),
        ));
    }
    let urls: Vec<String> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect();
    if urls.is_empty() {
        return Err(KernelError::plugin(
            "push_remote_not_found",
            format!("remote `{remote}` has no push URL"),
        ));
    }
    Ok(urls)
}

async fn check_push_commit(root: &str, source_oid: &str) -> Result<(), KernelError> {
    let output = Command::new("git")
        .args([
            "-C",
            root,
            "rev-parse",
            "--verify",
            &format!("{source_oid}^{{commit}}"),
        ])
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(io_err)?;
    let resolved = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if output.status.success() && resolved == source_oid {
        Ok(())
    } else {
        Err(KernelError::plugin(
            "push_commit_missing",
            format!("commit {source_oid} is not available in the repository"),
        ))
    }
}

fn same_repo_url(left: &str, right: &str) -> bool {
    normalize_repo_url(left)
        .zip(normalize_repo_url(right))
        .is_some_and(|(left, right)| left == right)
}

fn normalize_repo_url(raw: &str) -> Option<(String, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed
            .chars()
            .any(|character| character.is_control() || character.is_whitespace())
    {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix("file://") {
        return Some(("file".to_owned(), normalize_local_repo_path(rest)?));
    }
    if trimmed.starts_with('/') || trimmed.starts_with("./") || trimmed.starts_with("../") {
        return Some(("local".to_owned(), normalize_local_repo_path(trimmed)?));
    }
    if let Some((scheme, rest)) = trimmed.split_once("://") {
        let scheme = scheme.to_ascii_lowercase();
        if !matches!(
            scheme.as_str(),
            "https" | "http" | "ssh" | "git+ssh" | "git"
        ) {
            return None;
        }
        let (authority, path) = rest.split_once('/')?;
        let host = normalize_url_host(authority, &scheme)?;
        let path = normalize_hosted_repo_path(path)?;
        return Some((host, path));
    }
    let (left, path) = trimmed.split_once(':')?;
    if left.contains('/') || left.is_empty() {
        return None;
    }
    let host = left
        .rsplit('@')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !valid_host_name(&host) {
        return None;
    }
    let path = normalize_hosted_repo_path(path)?;
    Some((host, path))
}

fn normalize_url_host(authority: &str, scheme: &str) -> Option<String> {
    let hostport = authority.rsplit('@').next().unwrap_or_default();
    let (host, port) = hostport
        .rsplit_once(':')
        .map_or((hostport, None), |(host, port)| (host, Some(port)));
    let host = host.to_ascii_lowercase();
    if !valid_host_name(&host) {
        return None;
    }
    let default_port = match scheme {
        "https" => Some("443"),
        "http" => Some("80"),
        "ssh" | "git+ssh" | "git" => Some("22"),
        _ => None,
    };
    match port {
        Some(port) if Some(port) != default_port => Some(format!("{host}:{port}")),
        _ => Some(host),
    }
}

fn valid_host_name(host: &str) -> bool {
    !host.is_empty()
        && host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}

fn normalize_hosted_repo_path(path: &str) -> Option<String> {
    if path.contains('?') || path.contains('#') || path.contains('\\') {
        return None;
    }
    let clean = path.trim_matches('/');
    let clean = clean.strip_suffix(".git").unwrap_or(clean);
    if clean.is_empty()
        || clean
            .split('/')
            .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return None;
    }
    Some(clean.to_ascii_lowercase())
}

fn normalize_local_repo_path(path: &str) -> Option<String> {
    let clean = path.trim_end_matches('/');
    let clean = clean.strip_suffix(".git").unwrap_or(clean);
    if clean.is_empty() {
        None
    } else {
        Some(clean.to_owned())
    }
}

async fn git_diff(req: GitDiffReq) -> Result<Payload, KernelError> {
    let mut args = vec!["diff", "--unified=3"];
    if let Some(ref path) = req.path {
        args.push("--");
        args.push(path.as_str());
    }
    let raw = run_git(&req.root, &args).await.unwrap_or_default();
    if raw.trim().is_empty()
        && let Some(ref path) = req.path
        && let Ok(target) = resolve_scoped(&req.root, path)
        && let Ok(content) = fs::read_to_string(target)
    {
        return Payload::json(&untracked_diff(path, &content));
    }
    let path_label = req.path.unwrap_or_else(|| "Workspace diff".to_owned());
    Payload::json(&parse_unified_diff(&path_label, &raw))
}

async fn run_git(root: &str, args: &[&str]) -> Option<String> {
    if !Path::new(root).is_dir() {
        return None;
    }
    let output = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .await
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn parse_numstat(raw: &str) -> BTreeMap<String, (u32, u32)> {
    let mut map = BTreeMap::new();
    for line in raw.lines() {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() >= 3 {
            let add = parts[0].parse().unwrap_or(0);
            let del = parts[1].parse().unwrap_or(0);
            map.insert(parts[2].to_owned(), (add, del));
        }
    }
    map
}

fn parse_porcelain(raw: &str, stats: &BTreeMap<String, (u32, u32)>) -> Vec<GitChangedFile> {
    raw.lines()
        .filter_map(|line| {
            if line.len() < 4 {
                return None;
            }
            let status = line[..2].trim().to_owned();
            let path = line[3..].trim().to_owned();
            let (additions, deletions) = stats.get(&path).copied().unwrap_or((0, 0));
            Some(GitChangedFile {
                path,
                status,
                additions,
                deletions,
            })
        })
        .collect()
}

fn untracked_diff(path: &str, content: &str) -> GitDiffRes {
    let lines: Vec<DiffLine> = content
        .lines()
        .take(200)
        .enumerate()
        .map(|(idx, text)| DiffLine {
            kind: DiffLineKind::Add,
            line_no: Some(idx as u32 + 1),
            text: text.to_owned(),
        })
        .collect();
    let additions = lines.len() as u32;
    GitDiffRes {
        path: path.to_owned(),
        additions,
        deletions: 0,
        lines,
    }
}

pub fn parse_unified_diff(path: &str, raw: &str) -> GitDiffRes {
    let mut lines = Vec::new();
    let mut additions = 0_u32;
    let mut deletions = 0_u32;
    let mut line_no = 0_u32;
    for raw_line in raw.lines().take(300) {
        if raw_line.starts_with("diff ")
            || raw_line.starts_with("index ")
            || raw_line.starts_with("--- ")
            || raw_line.starts_with("+++ ")
        {
            continue;
        }
        if let Some(hunk) = raw_line.strip_prefix("@@") {
            line_no = parse_hunk_start(hunk);
            continue;
        }
        if let Some(text) = raw_line.strip_prefix('+') {
            line_no += 1;
            additions += 1;
            lines.push(DiffLine {
                kind: DiffLineKind::Add,
                line_no: Some(line_no),
                text: text.to_owned(),
            });
        } else if let Some(text) = raw_line.strip_prefix('-') {
            deletions += 1;
            lines.push(DiffLine {
                kind: DiffLineKind::Remove,
                line_no: None,
                text: text.to_owned(),
            });
        } else {
            line_no += 1;
            let text = raw_line.strip_prefix(' ').unwrap_or(raw_line);
            lines.push(DiffLine {
                kind: DiffLineKind::Context,
                line_no: Some(line_no),
                text: text.to_owned(),
            });
        }
    }
    GitDiffRes {
        path: path.to_owned(),
        additions,
        deletions,
        lines,
    }
}

fn parse_hunk_start(hunk: &str) -> u32 {
    hunk.split_whitespace()
        .find_map(|token| token.strip_prefix('+'))
        .and_then(|spec| spec.split(',').next())
        .and_then(|num| num.parse::<u32>().ok())
        .map(|n| n.saturating_sub(1))
        .unwrap_or(0)
}

fn truncate_text(raw: &str, limit: usize) -> String {
    if raw.len() <= limit {
        return raw.to_owned();
    }
    let mut end = limit;
    while !raw.is_char_boundary(end) && end > 0 {
        end -= 1;
    }
    format!("{}\n... (truncated)", &raw[..end])
}

fn io_err(error: std::io::Error) -> KernelError {
    KernelError::plugin("fs_io", error.to_string())
}

#[cfg(all(test, unix))]
#[path = "workspace_local_process_tests.rs"]
mod process_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_parent_directory_escape() {
        assert!(resolve_scoped(".", "../outside").is_err());
        assert!(resolve_scoped(".", "/etc/passwd").is_err());
    }
}
