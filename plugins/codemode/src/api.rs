use nacho_contracts::exec::{CodeModeRunReq, CodeModeRunRes, ExecRequest, ExecResult};
use nacho_contracts::llm::ToolDef;
use nacho_contracts::services;
use nacho_contracts::workspace::{
    DeleteFileReq, ListFilesReq, ListFilesRes, ReadFileReq, ReadFileRes, SnapshotReq, SnapshotRes,
    WriteFileReq,
};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, decode, encode};
use crate::vfs;

const TIMEOUT_MS: u64 = 15_000;

pub(crate) async fn dispatch<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    match (service, method) {
        (services::WORKSPACE, "read_file") => read_file(host, input).await,
        (services::WORKSPACE, "write_file") => write_file(host, input).await,
        (services::WORKSPACE, "delete_file") => delete_file(host, input).await,
        (services::WORKSPACE, "list_files") => list_files(host, input).await,
        (services::WORKSPACE, "snapshot") => snapshot(host, input).await,
        (services::CODEMODE, "tool_def") => tool_def(),
        (services::CODEMODE, "run") => run(host, input).await,
        _ => Err(unknown(service, method)),
    }
}

async fn read_file<H: Host>(host: &H, input: Value) -> Result<Value, HostError> {
    let request: ReadFileReq = decode(input)?;
    let content = vfs::read(host, &request.session_id, &request.path).await?;
    encode(&ReadFileRes { content })
}

async fn write_file<H: Host>(host: &H, input: Value) -> Result<Value, HostError> {
    let request: WriteFileReq = decode(input)?;
    vfs::write(host, &request.session_id, &request.path, &request.content).await?;
    Ok(Value::Null)
}

async fn delete_file<H: Host>(host: &H, input: Value) -> Result<Value, HostError> {
    let request: DeleteFileReq = decode(input)?;
    vfs::remove(host, &request.session_id, &request.path).await?;
    Ok(Value::Null)
}

async fn list_files<H: Host>(host: &H, input: Value) -> Result<Value, HostError> {
    let request: ListFilesReq = decode(input)?;
    let files = vfs::list(host, &request.session_id, &request.prefix).await?;
    encode(&ListFilesRes { files })
}

async fn snapshot<H: Host>(host: &H, input: Value) -> Result<Value, HostError> {
    let request: SnapshotReq = decode(input)?;
    let files = vfs::snapshot(host, &request.session_id).await?;
    encode(&SnapshotRes { files })
}

fn tool_def() -> Result<Value, HostError> {
    encode(&ToolDef {
        name: "code_exec".to_owned(),
        description: "Execute code against the session workspace in an isolated backend."
            .to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {
                "code": { "type": "string" },
                "language": { "type": "string" },
                "backend": {
                    "type": "string",
                    "enum": ["auto", "isolate", "container", "local_wasm"]
                }
            },
            "required": ["code"]
        }),
    })
}

async fn run<H: Host>(host: &H, input: Value) -> Result<Value, HostError> {
    let request: CodeModeRunReq = decode(input)?;
    let workspace_files = vfs::snapshot(host, &request.session_id).await?;
    let exec_request = ExecRequest {
        session_id: request.session_id.clone(),
        code: request.code,
        language: request.language,
        workspace_files,
        backend: request.backend,
        timeout_ms: TIMEOUT_MS,
    };
    let result: ExecResult = call_json(host, services::EXEC, "exec", &exec_request).await?;
    let report = vfs::commit(
        host,
        &request.session_id,
        result.file_changes,
        result.deleted_files,
    )
    .await?;
    encode(&CodeModeRunRes {
        stdout: result.stdout,
        stderr: result.stderr,
        exit_code: result.exit_code,
        files_modified: report.modified,
        files_deleted: report.deleted,
        backend_used: result.backend_used,
    })
}

fn unknown(service: &str, method: &str) -> HostError {
    HostError::new(
        "unknown_method",
        format!("unsupported call {service}.{method}"),
    )
}
