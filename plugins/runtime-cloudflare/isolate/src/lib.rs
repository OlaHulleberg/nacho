pub mod shell;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};

use nacho_contracts::exec::ExecResult;
use serde::{Deserialize, Serialize};

use crate::shell::{ShellRequest, ShellRunOutcome};

static LAST_LEN: AtomicUsize = AtomicUsize::new(0);

#[derive(Deserialize)]
struct ShellRpcReq {
    command: String,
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
    classify: bool,
}

#[derive(Serialize)]
struct ShellOutcomeRpc {
    result: ExecResult,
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
    if request.classify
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
    if request.classify {
        return ShellRpcRes {
            status: "builtin",
            missing_files: Vec::new(),
            network: None,
            network_cache: Vec::new(),
            outcome: None,
            needs_container: None,
        };
    }
    let conclusion = shell::execute(ShellRequest {
        command: request.command,
        cwd: String::new(),
        env: BTreeMap::new(),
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
            missing_command: outcome.missing_command,
        }
    }
}
