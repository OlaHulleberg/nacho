use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use nacho_boat_client::ownership::digest;
use nacho_contracts::exec::RepoHydration;
use nacho_contracts::services;
use nacho_contracts::workspace::{FileFingerprint, FileFingerprintsRes, SnapshotReq};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::client::{self, BoatConfig};
use crate::host::{Host, HostError, call_json};
use crate::hydrate::{self, BoatSessionState, StagedVfsIo};
use crate::manifest::WORKSPACE_ROOT;
use crate::sync::{self, Phase};

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct InspectWorkspaceReq {
    pub session_id: String,
    #[serde(default)]
    pub include_contents: bool,
    #[serde(default)]
    pub workspace_deferred: Option<bool>,
    #[serde(default)]
    pub workspace_files: BTreeMap<String, String>,
    #[serde(default)]
    pub pending_deletes: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReconcileMode {
    SafeRecover,
    FreshCopy,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct ReconcileWorkspaceReq {
    pub session_id: String,
    pub mode: ReconcileMode,
    #[serde(default)]
    pub expected_vm_revision: Option<String>,
    #[serde(default = "default_true")]
    pub preserve_backup: bool,
    #[serde(default)]
    pub allow_without_repo: bool,
    #[serde(default)]
    pub workspace_deferred: Option<bool>,
    #[serde(default)]
    pub workspace_files: BTreeMap<String, String>,
    #[serde(default)]
    pub pending_deletes: Vec<String>,
    #[serde(default)]
    pub hydration: Option<RepoHydration>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct VmEntryDigest {
    kind: String,
    sha256: String,
    #[serde(default)]
    size: Option<usize>,
}

#[derive(Debug, Clone, Deserialize)]
struct VmRepoState {
    is_repo: bool,
    branch: Option<String>,
    head: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct VmInspectOutput {
    baseline_present: bool,
    root_present: bool,
    vm_revision: Option<String>,
    #[serde(flatten)]
    repo: VmRepoState,
    #[serde(default)]
    baseline_entries: BTreeMap<String, Option<VmEntryDigest>>,
    #[serde(default)]
    disk_entries: BTreeMap<String, Option<VmEntryDigest>>,
    #[serde(default)]
    vm_changes: Vec<Value>,
    #[serde(default)]
    vm_files: BTreeMap<String, String>,
    #[serde(default)]
    omitted_files: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize)]
struct WorkspaceConflict {
    path: String,
    reason: String,
    stored_input_sha256: Option<String>,
    vm_baseline_sha256: Option<String>,
    vm_disk_sha256: Option<String>,
    vfs_sha256: Option<String>,
}

struct VfsSnapshot {
    deferred: bool,
    current: BTreeMap<String, FileFingerprint>,
    inline_files: BTreeMap<String, String>,
    deleted: Vec<String>,
}

struct RecoveryAnalysis {
    conflicts: Vec<WorkspaceConflict>,
    vfs_only_changes: Vec<String>,
    apply_paths: Vec<String>,
    deleted_paths: Vec<String>,
    preserved_hashes: BTreeMap<String, String>,
    expected_base_hashes: BTreeMap<String, Option<String>>,
}

struct VfsInput<'a> {
    session_id: &'a str,
    workspace_deferred: Option<bool>,
    workspace_files: &'a BTreeMap<String, String>,
    pending_deletes: &'a [String],
}

struct PathView<'a> {
    path: &'a str,
    stored: Option<&'a String>,
    base: Option<&'a VmEntryDigest>,
    disk: Option<&'a VmEntryDigest>,
    vfs: Option<&'a FileFingerprint>,
}

struct StagedRecovery {
    payload: Value,
    inputs: BTreeMap<String, String>,
    hydration_signature: Option<String>,
}

struct RecoverRun<'a, H: Host> {
    host: &'a H,
    cfg: &'a BoatConfig,
    req: &'a ReconcileWorkspaceReq,
    vfs: &'a VfsSnapshot,
    vm: &'a VmInspectOutput,
}

async fn load_vfs_snapshot<H: Host>(
    host: &H,
    session: &BoatSessionState,
    input: &VfsInput<'_>,
) -> Result<VfsSnapshot, HostError> {
    let deferred = input
        .workspace_deferred
        .unwrap_or(input.workspace_files.is_empty());
    let (current, inline_files) = if deferred {
        let req = SnapshotReq {
            session_id: input.session_id.to_owned(),
        };
        let res: FileFingerprintsRes =
            call_json(host, services::WORKSPACE, "fingerprints", &req).await?;
        (res.files, BTreeMap::new())
    } else {
        inline_vfs_entries(input.workspace_files, input.pending_deletes)
    };
    let mut deleted: BTreeSet<String> = input
        .pending_deletes
        .iter()
        .filter(|path| !current.contains_key(*path))
        .cloned()
        .collect();
    for path in session.inputs.keys() {
        if !current.contains_key(path) {
            deleted.insert(path.clone());
        }
    }
    Ok(VfsSnapshot {
        deferred,
        current,
        inline_files,
        deleted: deleted.into_iter().collect(),
    })
}

fn inline_vfs_entries(
    workspace_files: &BTreeMap<String, String>,
    pending_deletes: &[String],
) -> (BTreeMap<String, FileFingerprint>, BTreeMap<String, String>) {
    let pending: BTreeSet<&String> = pending_deletes.iter().collect();
    let mut current = BTreeMap::new();
    let mut inline_files = BTreeMap::new();
    for (path, content) in workspace_files {
        if pending.contains(path) {
            continue;
        }
        current.insert(
            path.clone(),
            FileFingerprint {
                sha256: digest(content.as_bytes()),
                size: content.len(),
            },
        );
        inline_files.insert(path.clone(), content.clone());
    }
    (current, inline_files)
}

async fn run_vm_inspect<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    sandbox_id: &str,
    include_contents: bool,
) -> Result<VmInspectOutput, HostError> {
    let mut env = BTreeMap::new();
    if include_contents {
        env.insert("NACHO_INSPECT_CONTENTS".to_owned(), "1".to_owned());
    }
    let raw = hydrate::workspace_command(host, cfg, sandbox_id, "inspect", &env).await?;
    serde_json::from_str(&raw)
        .map_err(|_| HostError::new("boat_workspace", "Incomplete workspace inspection response"))
}

fn entry_ref<'a>(
    map: &'a BTreeMap<String, Option<VmEntryDigest>>,
    path: &str,
) -> Option<&'a VmEntryDigest> {
    map.get(path).and_then(Option::as_ref)
}

fn matches_text(entry: Option<&VmEntryDigest>, sha256: &str) -> bool {
    entry.is_some_and(|item| item.kind == "text" && item.sha256 == sha256)
}

fn is_non_text(entry: Option<&VmEntryDigest>) -> bool {
    entry.is_some_and(|item| item.kind != "text")
}

fn push_conflict(analysis: &mut RecoveryAnalysis, view: &PathView<'_>, reason: &str) {
    analysis.conflicts.push(WorkspaceConflict {
        path: view.path.to_owned(),
        reason: reason.to_owned(),
        stored_input_sha256: view.stored.cloned(),
        vm_baseline_sha256: view.base.map(|item| item.sha256.clone()),
        vm_disk_sha256: view.disk.map(|item| item.sha256.clone()),
        vfs_sha256: view.vfs.map(|item| item.sha256.clone()),
    });
}

fn classify_present_vfs(
    view: &PathView<'_>,
    fp: &FileFingerprint,
    baseline_present: bool,
    analysis: &mut RecoveryAnalysis,
) {
    if baseline_present && matches_text(view.base, &fp.sha256) {
        analysis
            .preserved_hashes
            .insert(view.path.to_owned(), fp.sha256.clone());
        return;
    }
    if matches_text(view.disk, &fp.sha256) {
        analysis.apply_paths.push(view.path.to_owned());
        return;
    }
    if is_non_text(view.base) || is_non_text(view.disk) {
        push_conflict(analysis, view, "binary_or_symlink");
        return;
    }
    if !baseline_present {
        if view.disk.is_none() {
            analysis.apply_paths.push(view.path.to_owned());
            analysis
                .expected_base_hashes
                .insert(view.path.to_owned(), None);
            analysis.vfs_only_changes.push(view.path.to_owned());
        } else {
            push_conflict(analysis, view, "missing_baseline_disk_differs");
        }
        return;
    }
    if view.disk != view.base {
        push_conflict(analysis, view, "vm_dirty_conflict");
        return;
    }
    let base_sha = view.base.map(|item| item.sha256.as_str());
    if base_sha == view.stored.map(String::as_str) {
        analysis.apply_paths.push(view.path.to_owned());
        analysis
            .expected_base_hashes
            .insert(view.path.to_owned(), base_sha.map(str::to_owned));
        analysis.vfs_only_changes.push(view.path.to_owned());
    } else {
        push_conflict(analysis, view, "baseline_diverged");
    }
}

fn classify_deleted_vfs(
    view: &PathView<'_>,
    baseline_present: bool,
    analysis: &mut RecoveryAnalysis,
) {
    if view.disk.is_none() {
        analysis.deleted_paths.push(view.path.to_owned());
        return;
    }
    if is_non_text(view.base) || is_non_text(view.disk) {
        push_conflict(analysis, view, "binary_or_symlink");
    } else if !baseline_present {
        push_conflict(analysis, view, "missing_baseline_disk_differs");
    } else if view.disk != view.base {
        push_conflict(analysis, view, "vm_dirty_conflict");
    } else if view.base.map(|item| item.sha256.as_str()) == view.stored.map(String::as_str) {
        analysis.deleted_paths.push(view.path.to_owned());
        analysis.vfs_only_changes.push(view.path.to_owned());
    } else {
        push_conflict(analysis, view, "baseline_diverged");
    }
}

fn analyze(
    session: &BoatSessionState,
    vfs: &VfsSnapshot,
    vm: &VmInspectOutput,
) -> RecoveryAnalysis {
    let mut analysis = RecoveryAnalysis {
        conflicts: Vec::new(),
        vfs_only_changes: Vec::new(),
        apply_paths: Vec::new(),
        deleted_paths: Vec::new(),
        preserved_hashes: BTreeMap::new(),
        expected_base_hashes: BTreeMap::new(),
    };
    for (path, fp) in &vfs.current {
        let view = PathView {
            path,
            stored: session.inputs.get(path),
            base: entry_ref(&vm.baseline_entries, path),
            disk: entry_ref(&vm.disk_entries, path),
            vfs: Some(fp),
        };
        classify_present_vfs(&view, fp, vm.baseline_present, &mut analysis);
    }
    for path in &vfs.deleted {
        let view = PathView {
            path,
            stored: session.inputs.get(path),
            base: entry_ref(&vm.baseline_entries, path),
            disk: entry_ref(&vm.disk_entries, path),
            vfs: None,
        };
        classify_deleted_vfs(&view, vm.baseline_present, &mut analysis);
    }
    analysis
}

fn dirty_vm_files(vm: &VmInspectOutput) -> Vec<String> {
    vm.vm_changes
        .iter()
        .filter_map(|item| item["path"].as_str().map(str::to_owned))
        .collect()
}

fn sync_phase_summary(session: &BoatSessionState) -> (&'static str, Option<&str>) {
    match &session.sync {
        None => ("idle", None),
        Some(Phase::Preparing { .. }) => ("preparing", None),
        Some(Phase::Applying { revision, .. }) => ("applying", Some(revision.as_str())),
    }
}

pub(crate) async fn inspect<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    session: &BoatSessionState,
    req: &InspectWorkspaceReq,
) -> Result<Value, HostError> {
    let vfs_input = VfsInput {
        session_id: &req.session_id,
        workspace_deferred: req.workspace_deferred,
        workspace_files: &req.workspace_files,
        pending_deletes: &req.pending_deletes,
    };
    let vfs = load_vfs_snapshot(host, session, &vfs_input).await?;
    let vm = run_vm_inspect(host, cfg, &session.sandbox_id, req.include_contents).await?;
    let analysis = analyze(session, &vfs, &vm);
    let dirty = dirty_vm_files(&vm);
    let (phase, pending_revision) = sync_phase_summary(session);
    let diverged = session.revision != vm.vm_revision || session.diverged_baseline.is_some();
    Ok(json!({
        "session_id": req.session_id,
        "sandbox_id": session.sandbox_id,
        "generation": session.generation,
        "sync_epoch": session.sync_epoch,
        "sync_phase": phase,
        "stored_revision": session.revision,
        "pending_revision": pending_revision,
        "vm_revision": vm.vm_revision,
        "baseline_present": vm.baseline_present,
        "root_present": vm.root_present,
        "diverged": diverged,
        "can_safe_recover": vm.root_present && analysis.conflicts.is_empty(),
        "is_repo": vm.repo.is_repo,
        "branch": vm.repo.branch,
        "head": vm.repo.head,
        "dirty_vm_files": dirty,
        "vm_only_changes": vm.vm_changes,
        "vfs_only_changes": analysis.vfs_only_changes,
        "conflicts": analysis.conflicts,
        "vm_files": vm.vm_files,
        "omitted_files": vm.omitted_files,
    }))
}

async fn load_files_for_paths<H: Host>(
    io: &StagedVfsIo<'_, H>,
    vfs: &VfsSnapshot,
    paths: &[String],
) -> Result<(BTreeMap<String, String>, Vec<String>), HostError> {
    if paths.is_empty() {
        return Ok((BTreeMap::new(), Vec::new()));
    }
    if !vfs.deferred {
        let mut files = BTreeMap::new();
        for path in paths {
            if let Some(text) = vfs.inline_files.get(path) {
                files.insert(path.clone(), text.clone());
            }
        }
        return Ok((files, Vec::new()));
    }
    hydrate::load_staged_vfs_files(io, &vfs.current, paths).await
}

fn vfs_input_hashes(vfs: &VfsSnapshot) -> BTreeMap<String, String> {
    vfs.current
        .iter()
        .map(|(path, fp)| (path.clone(), fp.sha256.clone()))
        .collect()
}

fn recovery_prefix(
    session_id: &str,
    state: &BoatSessionState,
    mode: ReconcileMode,
    expected: Option<&str>,
) -> String {
    digest(
        json!({
            "session": session_id,
            "epoch": state.sync_epoch,
            "mode": mode,
            "expected": expected,
        })
        .to_string(),
    )
}

async fn execute_staged_recovery<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    state: &mut BoatSessionState,
    id: &str,
    staged_recovery: StagedRecovery,
) -> Result<String, HostError> {
    let text = serde_json::to_string(&staged_recovery.payload)
        .map_err(|err| HostError::new("serialize", err.to_string()))?;
    let revision = digest(text.as_bytes());
    let staged = format!("/tmp/nacho-{}.json", state.staging_key(&revision));
    if let Err(err) = client::write_file(host, cfg, &state.sandbox_id, &staged, &text).await {
        sync::release_preparing(host, id, state).await;
        return Err(err);
    }
    state.hydrated = true;
    state.revision = Some(revision.clone());
    state.inputs = staged_recovery.inputs;
    state.hydration_signature = staged_recovery.hydration_signature;
    sync::commit_phase(host, id, state, Some(&revision)).await?;
    sync::apply(host, cfg, state, (id, &revision), &BTreeMap::new()).await?;
    state.sync = None;
    state.diverged_baseline = None;
    Ok(revision)
}

async fn load_or_release<H: Host>(
    run: &RecoverRun<'_, H>,
    state: &BoatSessionState,
    prefix: &str,
    paths: &[String],
) -> Result<(BTreeMap<String, String>, Vec<String>), HostError> {
    let io = StagedVfsIo {
        host: run.host,
        cfg: run.cfg,
        session_id: &run.req.session_id,
        sandbox_id: &state.sandbox_id,
        prefix,
    };
    match load_files_for_paths(&io, run.vfs, paths).await {
        Ok(loaded) => Ok(loaded),
        Err(err) => {
            sync::release_preparing(run.host, &run.req.session_id, state).await;
            Err(err)
        }
    }
}

async fn run_safe_recover<H: Host>(
    run: &RecoverRun<'_, H>,
    state: &mut BoatSessionState,
) -> Result<Value, HostError> {
    let analysis = analyze(state, run.vfs, run.vm);
    if !run.vm.root_present {
        sync::release_preparing(run.host, &run.req.session_id, state).await;
        return Err(HostError::new(
            "boat_workspace",
            "Workspace directory is missing; use fresh_copy recovery mode",
        ));
    }
    if !analysis.conflicts.is_empty() {
        sync::release_preparing(run.host, &run.req.session_id, state).await;
        return Ok(json!({
            "ok": false,
            "mode": "safe_recover",
            "message": "Workspace recovery blocked by conflicts; inspect VM changes or stage a fresh_copy",
            "vm_revision": run.vm.vm_revision,
            "conflicts": analysis.conflicts,
            "dirty_vm_files": dirty_vm_files(run.vm),
            "vm_only_changes": run.vm.vm_changes,
        }));
    }
    let prefix = recovery_prefix(
        &run.req.session_id,
        state,
        run.req.mode,
        run.req.expected_vm_revision.as_deref(),
    );
    let (files, chunks) = load_or_release(run, state, &prefix, &analysis.apply_paths).await?;
    let payload = json!({
        "initial": false,
        "previous": state.revision,
        "hydration": Value::Null,
        "rehydrate": false,
        "files": files,
        "chunks": chunks,
        "deleted": analysis.deleted_paths,
        "recovery": {
            "mode": "safe_recover",
            "expected_vm_revision": run.req.expected_vm_revision,
            "preserved_hashes": analysis.preserved_hashes,
            "expected_base_hashes": analysis.expected_base_hashes,
        },
    });
    let staged = StagedRecovery {
        payload,
        inputs: vfs_input_hashes(run.vfs),
        hydration_signature: state.hydration_signature.clone(),
    };
    let revision =
        execute_staged_recovery(run.host, run.cfg, state, &run.req.session_id, staged).await?;
    Ok(json!({
        "ok": true,
        "mode": "safe_recover",
        "revision": revision,
        "applied_paths": analysis.vfs_only_changes,
        "preserved_vm_files": dirty_vm_files(run.vm),
        "conflicts": [],
    }))
}

fn fresh_copy_payload(
    req: &ReconcileWorkspaceReq,
    files: BTreeMap<String, String>,
    chunks: Vec<String>,
    backup_name: Option<&str>,
) -> Value {
    json!({
        "initial": true,
        "previous": Value::Null,
        "hydration": req.hydration,
        "rehydrate": false,
        "files": files,
        "chunks": chunks,
        "deleted": [],
        "recovery": {
            "mode": "fresh_copy",
            "expected_vm_revision": req.expected_vm_revision,
            "preserve_backup": req.preserve_backup,
            "backup_name": backup_name,
        },
    })
}

fn resolved_backup_path(backup_name: Option<String>, vm: &VmInspectOutput) -> Option<String> {
    backup_name
        .filter(|_| vm.root_present || vm.baseline_present)
        .map(|name| {
            Path::new(WORKSPACE_ROOT)
                .with_file_name(name)
                .to_string_lossy()
                .into_owned()
        })
}

async fn run_fresh_copy<H: Host>(
    run: &RecoverRun<'_, H>,
    state: &mut BoatSessionState,
) -> Result<Value, HostError> {
    let dirty = dirty_vm_files(run.vm);
    if !dirty.is_empty() && !run.req.preserve_backup {
        sync::release_preparing(run.host, &run.req.session_id, state).await;
        return Ok(json!({
            "ok": false,
            "mode": "fresh_copy",
            "message": "Workspace has VM-only changes; keep preserve_backup enabled or export changes first",
            "vm_revision": run.vm.vm_revision,
            "dirty_vm_files": dirty,
            "vm_only_changes": run.vm.vm_changes,
        }));
    }
    if run.vm.repo.is_repo && run.req.hydration.is_none() && !run.req.allow_without_repo {
        sync::release_preparing(run.host, &run.req.session_id, state).await;
        return Err(HostError::new(
            "boat_workspace",
            "Repository hydration metadata is required to stage a fresh copy of a Git workspace",
        ));
    }
    let prefix = recovery_prefix(
        &run.req.session_id,
        state,
        run.req.mode,
        run.req.expected_vm_revision.as_deref(),
    );
    let all_paths: Vec<String> = run.vfs.current.keys().cloned().collect();
    let (files, chunks) = load_or_release(run, state, &prefix, &all_paths).await?;
    let backup_name = run
        .req
        .preserve_backup
        .then(|| format!("workspace-recovery-{}-{}", state.sync_epoch, &prefix[..8]));
    let staged = StagedRecovery {
        payload: fresh_copy_payload(run.req, files, chunks, backup_name.as_deref()),
        inputs: vfs_input_hashes(run.vfs),
        hydration_signature: run.req.hydration.as_ref().map(hydrate::hydration_digest),
    };
    let revision =
        execute_staged_recovery(run.host, run.cfg, state, &run.req.session_id, staged).await?;
    Ok(json!({
        "ok": true,
        "mode": "fresh_copy",
        "revision": revision,
        "backup_path": resolved_backup_path(backup_name, run.vm),
        "preserved_vm_files": dirty,
    }))
}

pub(crate) async fn reconcile<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    session: &mut BoatSessionState,
    req: &ReconcileWorkspaceReq,
    has_expected_revision: bool,
) -> Result<Value, HostError> {
    if !has_expected_revision {
        return Err(HostError::new(
            "boat_workspace",
            "expected_vm_revision is required; call inspect_workspace before reconcile_workspace",
        ));
    }
    *session = sync::acquire(host, cfg, &req.session_id, session).await?;
    let vfs_input = VfsInput {
        session_id: &req.session_id,
        workspace_deferred: req.workspace_deferred,
        workspace_files: &req.workspace_files,
        pending_deletes: &req.pending_deletes,
    };
    let vfs = match load_vfs_snapshot(host, session, &vfs_input).await {
        Ok(snapshot) => snapshot,
        Err(err) => {
            sync::release_preparing(host, &req.session_id, session).await;
            return Err(err);
        }
    };
    let vm = match run_vm_inspect(host, cfg, &session.sandbox_id, false).await {
        Ok(output) => output,
        Err(err) => {
            sync::release_preparing(host, &req.session_id, session).await;
            return Err(err);
        }
    };
    if vm.vm_revision != req.expected_vm_revision {
        sync::release_preparing(host, &req.session_id, session).await;
        return Err(HostError::new(
            "boat_workspace",
            "VM baseline changed since inspection; re-inspect before reconciling",
        ));
    }
    let run = RecoverRun {
        host,
        cfg,
        req,
        vfs: &vfs,
        vm: &vm,
    };
    match req.mode {
        ReconcileMode::SafeRecover => run_safe_recover(&run, session).await,
        ReconcileMode::FreshCopy => run_fresh_copy(&run, session).await,
    }
}
