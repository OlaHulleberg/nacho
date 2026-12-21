pub mod shell;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};

use nacho_contracts::exec::ExecResult;
use nacho_contracts::workspace::FileFingerprint;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::shell::{ShellRequest, ShellRunOutcome};

static LAST_LEN: AtomicUsize = AtomicUsize::new(0);

#[derive(Deserialize)]
struct ShellRpcReq {
    command: String,
    #[serde(default)]
    cwd: String,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    keys: Vec<String>,
    #[serde(default)]
    sizes: BTreeMap<String, usize>,
    #[serde(default)]
    files: BTreeMap<String, String>,
    #[serde(default)]
    abort_on_missing: bool,
    #[serde(default)]
    network_cache: Vec<shell::net::NetResponse>,
    #[serde(default)]
    check_container: bool,
}

#[derive(Serialize)]
struct ShellOutcomeRpc {
    result: ExecResult,
    cwd: String,
    env: BTreeMap<String, String>,
    missing_command: Option<String>,
}

#[derive(Serialize)]
struct ShellRpcRes {
    status: &'static str,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    missing_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    network: Option<shell::net::NetRequest>,
    network_cache: Vec<shell::net::NetResponse>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    outcome: Option<ShellOutcomeRpc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    needs_container: Option<String>,
}

#[derive(Deserialize, Default)]
struct WorkspaceRpcReq {
    op: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    paths: Vec<String>,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    previous: Option<String>,
    #[serde(default)]
    old_text: Option<String>,
    #[serde(default)]
    new_text: Option<String>,
    #[serde(default)]
    start_line: Option<u32>,
    #[serde(default)]
    end_line: Option<u32>,
    #[serde(default)]
    prefix: String,
    #[serde(default)]
    keys: Vec<String>,
    #[serde(default)]
    files: BTreeMap<String, String>,
    #[serde(default)]
    sizes: BTreeMap<String, usize>,
    #[serde(default)]
    deleted_files: Vec<String>,
}

#[derive(Serialize)]
struct WorkspaceRpcRes {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    total_lines: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    additions: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    deletions: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    listed: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    files: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    file_sizes: BTreeMap<String, usize>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    fingerprints: BTreeMap<String, FileFingerprint>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    modified: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    deleted: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

impl WorkspaceRpcRes {
    fn ok() -> Self {
        Self {
            content: None,
            total_lines: None,
            additions: None,
            deletions: None,
            listed: Vec::new(),
            files: BTreeMap::new(),
            file_sizes: BTreeMap::new(),
            fingerprints: BTreeMap::new(),
            modified: Vec::new(),
            deleted: Vec::new(),
            error_code: None,
            error: None,
        }
    }

    fn fail(code: &str, message: impl Into<String>) -> Self {
        let mut res = Self::ok();
        res.error_code = Some(code.to_owned());
        res.error = Some(message.into());
        res
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn alloc(len: usize) -> *mut u8 {
    let mut bytes = vec![0_u8; len];
    let ptr = bytes.as_mut_ptr();
    std::mem::forget(bytes);
    ptr
}

#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[unsafe(no_mangle)]
pub extern "C" fn dealloc(ptr: *mut u8, len: usize) {
    if ptr.is_null() {
        return;
    }
    unsafe {
        let _ = Vec::from_raw_parts(ptr, len, len);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn last_len() -> usize {
    LAST_LEN.load(Ordering::Relaxed)
}

fn respond<T: Serialize>(value: &T) -> *mut u8 {
    let bytes = serde_json::to_vec(value).unwrap_or_else(|_| b"{\"status\":\"error\"}".to_vec());
    LAST_LEN.store(bytes.len(), Ordering::Relaxed);
    let boxed = bytes.into_boxed_slice();
    Box::into_raw(boxed) as *mut u8
}

#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[unsafe(no_mangle)]
pub extern "C" fn run_shell(ptr: *const u8, len: usize) -> *mut u8 {
    let input = unsafe { std::slice::from_raw_parts(ptr, len) };
    let response = match serde_json::from_slice::<ShellRpcReq>(input) {
        Ok(request) => shell_response(request),
        Err(error) => ShellRpcRes {
            status: "error",
            missing_files: Vec::new(),
            network: None,
            network_cache: Vec::new(),
            outcome: None,
            needs_container: Some(error.to_string()),
        },
    };
    respond(&response)
}

fn shell_response(request: ShellRpcReq) -> ShellRpcRes {
    if request.check_container
        && let Some(reason) = shell::command_needs_container(&request.command)
    {
        return ShellRpcRes {
            status: "needs_container",
            missing_files: Vec::new(),
            network: None,
            network_cache: request.network_cache,
            outcome: None,
            needs_container: Some(reason),
        };
    }
    let conclusion = shell::execute(ShellRequest {
        command: request.command,
        cwd: request.cwd,
        env: request.env,
        keys: request.keys,
        sizes: request.sizes,
        files: request.files,
        abort_on_missing: request.abort_on_missing,
        network_cache: request.network_cache,
    });
    shell_conclusion_response(conclusion)
}

fn shell_conclusion_response(conclusion: shell::ShellRunConclusion) -> ShellRpcRes {
    if let Some(request) = conclusion.pending_network {
        return ShellRpcRes {
            status: "need_network",
            missing_files: Vec::new(),
            network: Some(request),
            network_cache: conclusion.network_cache,
            outcome: None,
            needs_container: None,
        };
    }
    if !conclusion.missing_files.is_empty() {
        return ShellRpcRes {
            status: "need_files",
            missing_files: conclusion.missing_files,
            network: None,
            network_cache: conclusion.network_cache,
            outcome: None,
            needs_container: None,
        };
    }
    ShellRpcRes {
        status: "done",
        missing_files: Vec::new(),
        network: None,
        network_cache: conclusion.network_cache,
        outcome: conclusion.outcome.map(ShellOutcomeRpc::from),
        needs_container: None,
    }
}

impl From<ShellRunOutcome> for ShellOutcomeRpc {
    fn from(outcome: ShellRunOutcome) -> Self {
        Self {
            result: outcome.result,
            cwd: outcome.cwd,
            env: outcome.env,
            missing_command: outcome.missing_command,
        }
    }
}

#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[unsafe(no_mangle)]
pub extern "C" fn run_workspace(ptr: *const u8, len: usize) -> *mut u8 {
    let input = unsafe { std::slice::from_raw_parts(ptr, len) };
    let response = serde_json::from_slice::<WorkspaceRpcReq>(input)
        .map(workspace_op)
        .unwrap_or_else(|error| WorkspaceRpcRes::fail("invalid_request", error.to_string()));
    respond(&response)
}

fn workspace_op(request: WorkspaceRpcReq) -> WorkspaceRpcRes {
    match request.op.as_str() {
        "validate_path" => validate_path_op(&request),
        "validate_paths" => validate_paths_op(&request),
        "read_file" => read_file_op(&request),
        "write_file" => write_file_op(&request),
        "edit_file" => edit_file_op(&request),
        "list_files" => list_files_op(&request),
        "snapshot" => snapshot_op(&request),
        "file_sizes" => file_sizes_op(&request),
        "fingerprints" => fingerprints_op(&request),
        "commit" => commit_op(&request),
        _ => WorkspaceRpcRes::fail("unknown_op", &request.op),
    }
}

fn validate_workspace_path(path: &str) -> bool {
    !(path.is_empty()
        || path.starts_with('/')
        || path.starts_with('\\')
        || path.split(['/', '\\']).any(|segment| segment == ".."))
}

fn validate_path_op(request: &WorkspaceRpcReq) -> WorkspaceRpcRes {
    let path = request.path.as_deref().unwrap_or_default();
    if validate_workspace_path(path) {
        WorkspaceRpcRes::ok()
    } else {
        WorkspaceRpcRes::fail("invalid_path", format!("unsafe workspace path: {path}"))
    }
}

fn validate_paths_op(request: &WorkspaceRpcReq) -> WorkspaceRpcRes {
    for path in &request.paths {
        if !validate_workspace_path(path) {
            return WorkspaceRpcRes::fail("invalid_path", format!("unsafe workspace path: {path}"));
        }
    }
    WorkspaceRpcRes::ok()
}

fn validate_map_paths(files: &BTreeMap<String, String>) -> Option<String> {
    files
        .keys()
        .find(|path| !validate_workspace_path(path))
        .cloned()
}

fn snapshot_op(request: &WorkspaceRpcReq) -> WorkspaceRpcRes {
    if let Some(path) = validate_map_paths(&request.files) {
        return WorkspaceRpcRes::fail("invalid_path", format!("unsafe workspace path: {path}"));
    }
    let mut res = WorkspaceRpcRes::ok();
    res.files = request.files.clone();
    res
}

fn file_sizes_op(request: &WorkspaceRpcReq) -> WorkspaceRpcRes {
    for path in request.sizes.keys() {
        if !validate_workspace_path(path) {
            return WorkspaceRpcRes::fail("invalid_path", format!("unsafe workspace path: {path}"));
        }
    }
    let mut res = WorkspaceRpcRes::ok();
    res.file_sizes = request.sizes.clone();
    res
}

fn read_file_op(request: &WorkspaceRpcReq) -> WorkspaceRpcRes {
    let path = request.path.as_deref().unwrap_or_default();
    if !validate_workspace_path(path) {
        return WorkspaceRpcRes::fail("invalid_path", format!("unsafe workspace path: {path}"));
    }
    let Some(content) = request.content.as_deref() else {
        return WorkspaceRpcRes::ok();
    };
    let total_lines = content.lines().count() as u32;
    let sliced = slice_lines(content, request.start_line, request.end_line);
    let mut res = WorkspaceRpcRes::ok();
    res.content = Some(sliced);
    res.total_lines = Some(total_lines);
    res
}

fn slice_lines(content: &str, start: Option<u32>, end: Option<u32>) -> String {
    let lines: Vec<&str> = content.lines().collect();
    let total = lines.len() as u32;
    let first = start.unwrap_or(1).max(1);
    let last = end.unwrap_or(total).min(total);
    if first > total || last < first {
        return String::new();
    }
    lines
        .iter()
        .enumerate()
        .filter(|(index, _)| {
            let number = *index as u32 + 1;
            number >= first && number <= last
        })
        .map(|(_, line)| *line)
        .collect::<Vec<&str>>()
        .join("\n")
}

fn diff_counts(old_text: &str, new_text: &str) -> (u32, u32) {
    let old_lines: Vec<&str> = old_text.lines().collect();
    let new_lines: Vec<&str> = new_text.lines().collect();
    if old_lines.len() > 1200 || new_lines.len() > 1200 {
        return (new_lines.len() as u32, old_lines.len() as u32);
    }
    let mut table = vec![vec![0u32; new_lines.len() + 1]; old_lines.len() + 1];
    for (old_index, old_line) in old_lines.iter().enumerate() {
        for (new_index, new_line) in new_lines.iter().enumerate() {
            table[old_index + 1][new_index + 1] = if old_line == new_line {
                table[old_index][new_index] + 1
            } else {
                table[old_index][new_index + 1].max(table[old_index + 1][new_index])
            };
        }
    }
    let common = table[old_lines.len()][new_lines.len()];
    (
        new_lines.len() as u32 - common,
        old_lines.len() as u32 - common,
    )
}

fn write_file_op(request: &WorkspaceRpcReq) -> WorkspaceRpcRes {
    let path = request.path.as_deref().unwrap_or_default();
    if !validate_workspace_path(path) {
        return WorkspaceRpcRes::fail("invalid_path", format!("unsafe workspace path: {path}"));
    }
    let previous = request.previous.as_deref().unwrap_or_default();
    let content = request.content.as_deref().unwrap_or_default();
    let (additions, deletions) = diff_counts(previous, content);
    let mut res = WorkspaceRpcRes::ok();
    res.additions = Some(additions);
    res.deletions = Some(deletions);
    res
}

fn edit_file_op(request: &WorkspaceRpcReq) -> WorkspaceRpcRes {
    let path = request.path.as_deref().unwrap_or_default();
    if !validate_workspace_path(path) {
        return WorkspaceRpcRes::fail("invalid_path", format!("unsafe workspace path: {path}"));
    }
    let current = request.content.as_deref().unwrap_or_default();
    let old_text = request.old_text.as_deref().unwrap_or_default();
    let new_text = request.new_text.as_deref().unwrap_or_default();
    if !current.contains(old_text) {
        return WorkspaceRpcRes::fail("old_text_not_found", "old_text was not found in the file");
    }
    let updated = current.replacen(old_text, new_text, 1);
    let (additions, deletions) = diff_counts(old_text, new_text);
    let mut res = WorkspaceRpcRes::ok();
    res.content = Some(updated);
    res.additions = Some(additions);
    res.deletions = Some(deletions);
    res
}

fn list_files_op(request: &WorkspaceRpcReq) -> WorkspaceRpcRes {
    let mut listed = request
        .keys
        .iter()
        .filter(|key| key.starts_with(&request.prefix))
        .cloned()
        .collect::<Vec<_>>();
    listed.sort();
    listed.dedup();
    let mut res = WorkspaceRpcRes::ok();
    res.listed = listed;
    res
}

fn fingerprints_op(request: &WorkspaceRpcReq) -> WorkspaceRpcRes {
    let mut fingerprints = BTreeMap::new();
    for (path, content) in &request.files {
        let sha256 = hex_lower(Sha256::digest(content.as_bytes()));
        fingerprints.insert(
            path.clone(),
            FileFingerprint {
                sha256,
                size: content.len(),
            },
        );
    }
    let mut res = WorkspaceRpcRes::ok();
    res.fingerprints = fingerprints;
    res
}

fn commit_op(request: &WorkspaceRpcReq) -> WorkspaceRpcRes {
    let mut modified = Vec::new();
    for path in request.files.keys() {
        if !validate_workspace_path(path) {
            return WorkspaceRpcRes::fail("invalid_path", format!("unsafe workspace path: {path}"));
        }
        modified.push(path.clone());
    }
    let mut deleted = Vec::new();
    for path in &request.deleted_files {
        if !validate_workspace_path(path) {
            return WorkspaceRpcRes::fail("invalid_path", format!("unsafe workspace path: {path}"));
        }
        deleted.push(path.clone());
    }
    let mut res = WorkspaceRpcRes::ok();
    res.modified = modified;
    res.deleted = deleted;
    res
}

fn hex_lower(bytes: impl AsRef<[u8]>) -> String {
    use std::fmt::Write as _;
    let bytes = bytes.as_ref();
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}
