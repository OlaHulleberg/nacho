use nacho_contracts::exec::{
    CodeModeRunReq, CodeModeRunRes, ComputeTier, ExecBackendHint, ExecRequest, ExecResult,
    ExecWorkspaceReq, ExecWorkspaceRes, RepoHydration,
};
use nacho_contracts::llm::ToolDef;
use nacho_contracts::services;
use nacho_contracts::storage::{KvGetReq, KvGetRes, KvPutReq};
use nacho_contracts::workspace::{
    DeleteFileReq, FileFingerprintsRes, FileSizesRes, ListFilesReq, ListFilesRes, ReadFileReq,
    ReadFileRes, ReadFilesReq, ReadFilesRes, SnapshotReq, SnapshotRes, WriteFileReq,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

use crate::host::{Host, HostError, call_json, call_void, decode, encode};
use crate::vfs;

const ISOLATE_TIMEOUT_MS: u64 = 15_000;
const AUTO_TIMEOUT_MS: u64 = 180_000;
const CONTAINER_TIMEOUT_MS: u64 = 300_000;
const MAX_TIMEOUT_MS: u64 = 600_000;
const HYDRATION_NAMESPACE: &str = "repo_hydration";
const WORKSPACE_BINDING_NAMESPACE: &str = "orchestration_workspace";

pub(crate) async fn resolve_workspace_session_id<H: Host>(host: &H, session_id: &str) -> String {
    let req = KvGetReq {
        namespace: WORKSPACE_BINDING_NAMESPACE.to_owned(),
        key: session_id.to_owned(),
    };
    let Ok(res) = call_json::<_, _, KvGetRes>(host, services::STORAGE, "kv_get", &req).await
    else {
        return session_id.to_owned();
    };
    res.value
        .as_ref()
        .and_then(|value| value.get("root_session_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|root| !root.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| session_id.to_owned())
}

#[derive(Deserialize)]
struct SetHydrationReq {
    session_id: String,
    hydration: RepoHydration,
}

#[derive(Deserialize)]
struct GetHydrationReq {
    session_id: String,
}

pub(crate) async fn dispatch<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    dispatch_with(host, service, method, input, false).await
}

pub(crate) async fn dispatch_with<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
    defer_workspace: bool,
) -> Result<Value, HostError> {
    match (service, method) {
        (services::WORKSPACE, "commit") => commit(host, input).await,
        (services::WORKSPACE, "read_file") => read_file(host, input).await,
        (services::WORKSPACE, "read_files") => read_files(host, input).await,
        (services::WORKSPACE, "write_file") => write_file(host, input).await,
        (services::WORKSPACE, "delete_file") => delete_file(host, input).await,
        (services::WORKSPACE, "list_files") => list_files(host, input).await,
        (services::WORKSPACE, "fingerprints") => fingerprints(host, input).await,
        (services::WORKSPACE, "snapshot") => snapshot(host, input).await,
        (services::WORKSPACE, "file_sizes" | "file_sizes_uncached") => {
            file_sizes(host, input).await
        }
        (services::WORKSPACE, "set_hydration") => set_hydration(host, input).await,
        (services::WORKSPACE, "get_hydration") => get_hydration(host, input).await,
        (services::CODEMODE, "tool_def") => tool_def(),
        (services::CODEMODE, "run") => run(host, input, defer_workspace).await,
        _ => Err(unknown(service, method)),
    }
}

async fn set_hydration<H: Host>(host: &H, input: Value) -> Result<Value, HostError> {
    let request: SetHydrationReq = decode(input)?;
    let value = encode(&request.hydration)?;
    let key = resolve_workspace_session_id(host, &request.session_id).await;
    let put = KvPutReq {
        namespace: HYDRATION_NAMESPACE.to_owned(),
        key,
        value,
    };
    call_void(host, services::STORAGE, "kv_put", &put).await?;
    Ok(Value::Null)
}

async fn get_hydration<H: Host>(host: &H, input: Value) -> Result<Value, HostError> {
    let request: GetHydrationReq = decode(input)?;
    let key = resolve_workspace_session_id(host, &request.session_id).await;
    let hydration = load_hydration(host, &key).await;
    encode(&hydration)
}

async fn load_hydration<H: Host>(host: &H, session_id: &str) -> Option<RepoHydration> {
    let req = KvGetReq {
        namespace: HYDRATION_NAMESPACE.to_owned(),
        key: session_id.to_owned(),
    };
    let res: KvGetRes = call_json(host, services::STORAGE, "kv_get", &req).await.ok()?;
    let value = res.value?;
    serde_json::from_value(value).ok()
}

fn effective_timeout_ms(
    backend: ExecBackendHint,
    compute_tier: Option<ComputeTier>,
    requested: Option<u64>,
) -> u64 {
    let default_ms = match backend {
        ExecBackendHint::Isolate | ExecBackendHint::LocalWasm => ISOLATE_TIMEOUT_MS,
        ExecBackendHint::Container => CONTAINER_TIMEOUT_MS,
        ExecBackendHint::Auto
            if matches!(
                compute_tier,
                Some(ComputeTier::Standard | ComputeTier::Large)
            ) =>
        {
            CONTAINER_TIMEOUT_MS
        }
        ExecBackendHint::Auto => AUTO_TIMEOUT_MS,
    };
    requested.unwrap_or(default_ms).clamp(1_000, MAX_TIMEOUT_MS)
}

fn exec_workspace_unavailable(error: &HostError) -> bool {
    let lower = error.message.to_ascii_lowercase();
    error.code == "unknown"
        || (matches!(
            error.code.as_str(),
            "unknown_method" | "unknown_service" | "service_not_found" | "unknown" | "kernel"
        ) && (lower.contains("unknown method")
            || lower.contains("unknown_method")
            || lower.contains("unknown_service")
            || lower.contains("service_not_found")
            || lower.contains("unknown exec method")))
}

async fn exec_workspace<H: Host>(
    host: &H,
    request: &ExecWorkspaceReq,
) -> Result<Option<ExecWorkspaceRes>, HostError> {
    match call_json::<_, _, ExecWorkspaceRes>(host, services::EXEC, "workspace", request).await {
        Ok(response) => Ok(Some(response)),
        Err(error) if exec_workspace_unavailable(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

async fn read_file<H: Host>(host: &H, input: Value) -> Result<Value, HostError> {
    let request: ReadFileReq = decode(input)?;
    let session = resolve_workspace_session_id(host, &request.session_id).await;
    let exec = ExecWorkspaceReq {
        session_id: session.clone(),
        op: "read_file".to_owned(),
        path: Some(request.path.clone()),
        ..ExecWorkspaceReq::default()
    };
    if let Some(response) = exec_workspace(host, &exec).await? {
        return encode(&ReadFileRes {
            content: response.content,
        });
    }
    let content = vfs::read(host, &session, &request.path).await?;
    encode(&ReadFileRes { content })
}

async fn read_files<H: Host>(host: &H, input: Value) -> Result<Value, HostError> {
    let request: ReadFilesReq = decode(input)?;
    let session = resolve_workspace_session_id(host, &request.session_id).await;
    let exec = ExecWorkspaceReq {
        session_id: session.clone(),
        op: "read_files".to_owned(),
        paths: request.paths.clone(),
        ..ExecWorkspaceReq::default()
    };
    if let Some(response) = exec_workspace(host, &exec).await? {
        return encode(&ReadFilesRes {
            files: response.files,
        });
    }
    let files = vfs::read_many(host, &session, &request.paths).await?;
    encode(&ReadFilesRes { files })
}

async fn write_file<H: Host>(host: &H, input: Value) -> Result<Value, HostError> {
    let request: WriteFileReq = decode(input)?;
    let session = resolve_workspace_session_id(host, &request.session_id).await;
    let exec = ExecWorkspaceReq {
        session_id: session.clone(),
        op: "write_file".to_owned(),
        path: Some(request.path.clone()),
        content: Some(request.content.clone()),
        ..ExecWorkspaceReq::default()
    };
    if exec_workspace(host, &exec).await?.is_some() {
        return Ok(Value::Null);
    }
    vfs::write(host, &session, &request.path, &request.content).await?;
    Ok(Value::Null)
}

async fn delete_file<H: Host>(host: &H, input: Value) -> Result<Value, HostError> {
    let request: DeleteFileReq = decode(input)?;
    let session = resolve_workspace_session_id(host, &request.session_id).await;
    let exec = ExecWorkspaceReq {
        session_id: session.clone(),
        op: "delete_file".to_owned(),
        path: Some(request.path.clone()),
        ..ExecWorkspaceReq::default()
    };
    if exec_workspace(host, &exec).await?.is_some() {
        return Ok(Value::Null);
    }
    vfs::remove(host, &session, &request.path).await?;
    Ok(Value::Null)
}

async fn list_files<H: Host>(host: &H, input: Value) -> Result<Value, HostError> {
    let request: ListFilesReq = decode(input)?;
    let session = resolve_workspace_session_id(host, &request.session_id).await;
    let exec = ExecWorkspaceReq {
        session_id: session.clone(),
        op: "list_files".to_owned(),
        prefix: request.prefix.clone(),
        ..ExecWorkspaceReq::default()
    };
    if let Some(response) = exec_workspace(host, &exec).await? {
        return encode(&ListFilesRes {
            files: response.listed,
        });
    }
    let files = vfs::list(host, &session, &request.prefix).await?;
    encode(&ListFilesRes { files })
}

async fn fingerprints<H: Host>(host: &H, input: Value) -> Result<Value, HostError> {
    let request: SnapshotReq = decode(input)?;
    let session = resolve_workspace_session_id(host, &request.session_id).await;
    let exec = ExecWorkspaceReq {
        session_id: session.clone(),
        op: "fingerprints".to_owned(),
        ..ExecWorkspaceReq::default()
    };
    if let Some(response) = exec_workspace(host, &exec).await? {
        return encode(&FileFingerprintsRes {
            files: response.fingerprints,
        });
    }
    let files = vfs::fingerprints(host, &session).await?;
    encode(&FileFingerprintsRes { files })
}

async fn snapshot<H: Host>(host: &H, input: Value) -> Result<Value, HostError> {
    let request: SnapshotReq = decode(input)?;
    let session = resolve_workspace_session_id(host, &request.session_id).await;
    let exec = ExecWorkspaceReq {
        session_id: session.clone(),
        op: "snapshot".to_owned(),
        ..ExecWorkspaceReq::default()
    };
    if let Some(response) = exec_workspace(host, &exec).await? {
        return encode(&SnapshotRes {
            files: response.files,
        });
    }
    let files = vfs::snapshot(host, &session).await?;
    encode(&SnapshotRes { files })
}

async fn file_sizes<H: Host>(host: &H, input: Value) -> Result<Value, HostError> {
    let request: SnapshotReq = decode(input)?;
    let session = resolve_workspace_session_id(host, &request.session_id).await;
    let exec = ExecWorkspaceReq {
        session_id: session.clone(),
        op: "file_sizes".to_owned(),
        ..ExecWorkspaceReq::default()
    };
    if let Some(response) = exec_workspace(host, &exec).await? {
        return encode(&FileSizesRes {
            files: response.file_sizes,
        });
    }
    let files = vfs::file_sizes(host, &session).await?;
    encode(&FileSizesRes { files })
}

fn tool_def() -> Result<Value, HostError> {
    encode(&ToolDef {
        name: "code_exec".to_owned(),
        description: "Run JS in the workspace. Use await listTools() for schemas, await tools.name(args) or await callTool(name, args) for harness tools. Returns parsed JSON or text; throws on failure."
            .to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {
                "code": { "type": "string" },
                "language": { "type": "string" },
                "backend": {
                    "type": "string",
                    "enum": ["auto", "isolate", "container", "local_wasm"]
                },
                "compute_tier": {
                    "type": "string",
                    "enum": ["small", "standard", "large"],
                    "description": "Optional sandbox compute size: small (lightweight default), standard (medium builds/tests), or large (heavy compilation/memory workloads)"
                }
            },
            "required": ["code"]
        }),
    })
}

async fn run<H: Host>(
    host: &H,
    input: Value,
    defer_workspace: bool,
) -> Result<Value, HostError> {
    let bindings = input.get("bindings").cloned().unwrap_or(Value::Null);
    let request: CodeModeRunReq = decode(input)?;
    let logical_session_id = request
        .logical_session_id
        .clone()
        .unwrap_or_else(|| request.session_id.clone());
    let session = resolve_workspace_session_id(host, &request.session_id).await;
    let workspace_files = if defer_workspace {
        BTreeMap::new()
    } else {
        vfs::snapshot(host, &session).await?
    };
    let hydration = load_hydration(host, &session).await;
    let timeout_ms = effective_timeout_ms(request.backend, request.compute_tier, request.timeout_ms);
    let exec_request = ExecRequest {
        session_id: session.clone(),
        code: request.code,
        language: request.language,
        workspace_files,
        workspace_epoch: None,
        workspace_head_seq: None,
        workspace_deferred: defer_workspace,
        backend: request.backend,
        compute_tier: request.compute_tier,
        timeout_ms,
        hydration,
        logical_session_id: Some(logical_session_id),
        invocation: request.invocation,
        git_handle: None,
    };
    let result: ExecResult = if matches!(exec_request.language.as_str(), "js" | "javascript")
        && exec_request.backend != ExecBackendHint::Container
    {
        host.javascript(&exec_request, bindings).await?
    } else {
        call_json(host, services::EXEC, "exec", &exec_request).await?
    };
    commit_result(host, session, result).await
}

async fn commit(host: &impl Host, mut input: Value) -> Result<Value, HostError> {
    if let Some(fields) = input.as_object_mut() {
        fields.insert("op".into(), json!("commit"));
    }
    let mut req: ExecWorkspaceReq = decode(input)?;
    req.session_id = resolve_workspace_session_id(host, &req.session_id).await;
    encode(&commit_workspace(host, req).await?)
}

fn sha256_hex(text: &str) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;

    let mut hash = String::with_capacity(64);
    for byte in Sha256::digest(text) {
        let _ = write!(hash, "{byte:02x}");
    }
    hash
}

async fn commit_workspace(
    host: &impl Host,
    mut req: ExecWorkspaceReq,
) -> Result<ExecWorkspaceRes, HostError> {
    if let Some(response) = exec_workspace(host, &req).await? {
        return Ok(response);
    }
    let mut response = ExecWorkspaceRes::default();
    let mut deletes: BTreeSet<_> = req.deleted_files.into_iter().collect();
    for (path, expected) in req.expected_hashes {
        let desired = req.files.get(&path);
        if desired.is_none() && !deletes.contains(&path) {
            continue;
        }
        let current = vfs::read(host, &req.session_id, &path).await?;
        if current.as_ref() == desired {
            if desired.is_some() {
                response.modified.push(path.clone());
            } else {
                response.deleted.push(path.clone());
            }
        } else if current.as_deref().map(sha256_hex) == expected {
            continue;
        }
        req.files.remove(&path);
        deletes.remove(&path);
    }
    let report = vfs::commit(host, &req.session_id, req.files, deletes).await?;
    response.modified.extend(report.modified);
    response.deleted.extend(report.deleted);
    Ok(response)
}

async fn commit_result(
    host: &impl Host,
    session: String,
    result: ExecResult,
) -> Result<Value, HostError> {
    let report = if result.workspace_committed {
        ExecWorkspaceRes {
            modified: result.file_changes.into_keys().collect(),
            deleted: result.deleted_files,
            ..ExecWorkspaceRes::default()
        }
    } else {
        let req = ExecWorkspaceReq {
            session_id: session,
            op: "commit".to_owned(),
            files: result.file_changes,
            deleted_files: result.deleted_files,
            ..ExecWorkspaceReq::default()
        };
        commit_workspace(host, req).await?
    };
    encode(&CodeModeRunRes {
        stdout: result.stdout,
        stderr: result.stderr,
        exit_code: result.exit_code,
        files_modified: report.modified,
        files_deleted: report.deleted,
        backend_used: result.backend_used,
        pending: result.pending,
    })
}

fn unknown(service: &str, method: &str) -> HostError {
    HostError::new(
        "unknown_method",
        format!("unsupported call {service}.{method}"),
    )
}
