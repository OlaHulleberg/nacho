use nacho_contracts::file_store::{
    DownloadContent, FileDownload, MAX_FILE_BYTES, MAX_OUTPUT_FILE_BYTES, ResolveForSessionRes,
};
use nacho_contracts::llm::ToolDef;
use nacho_contracts::projects::SessionProjectRes;
use nacho_contracts::runtime::ThreadRuntimeRes;
use nacho_contracts::services;
use nacho_contracts::session::{GetEventsRes, GetSessionRes, SessionMeta};
use nacho_contracts::storage::KvGetRes;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void, decode};

const LAUNCHES: &str = "orchestration_launchers";

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Push,
    Pull,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TransferSource {
    Workspace,
    Container,
    Attachment,
    Output,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileTransfer {
    pub thread_id: String,
    pub direction: Direction,
    pub source: TransferSource,
    pub source_path: String,
    pub destination: String,
}

pub(crate) fn definition() -> ToolDef {
    ToolDef {
        name: "transfer_thread_file".into(),
        description: "Copy one file (up to 512 MiB) to or from a thread you launched on this runtime. Launch without a message, push, then send_to_thread. Cloud destinations are in the Linux container (use backend=container); local threads need bound projects. Paths must be relative and non-hidden. Never overwrites.".into(),
        parameters: json!({
            "type":"object","additionalProperties":false,
            "properties":{
                "thread_id":{"type":"string","description":"Exact launched thread ID or child_session_id (local or sandboxed)"},
                "direction":{"enum":["push","pull"],"type":"string"},
                "source":{"enum":["workspace","container","attachment","output"],"type":"string"},
                "source_path":{"type":"string","description":"Relative source path, user attachment ID (push only), or attach_file output ID from assistant_attachment events"},
                "destination":{"type":"string","description":"New file path under the receiving workspace root"}
            },
            "required":["thread_id","direction","source","source_path","destination"]
        }),
    }
}

fn denied() -> HostError {
    HostError::new(
        "transfer_denied",
        "Expected an active thread launched by this session",
    )
}

fn valid_path(path: &str) -> bool {
    path.len() <= 1024
        && path.trim() == path
        && !path.contains(['\\', ':'])
        && !path.chars().any(char::is_control)
        && path
            .split('/')
            .all(|p| !p.is_empty() && !p.starts_with('.') && p.len() <= 255)
}

impl FileTransfer {
    pub fn valid(&self) -> bool {
        let path = &self.source_path;
        let source_ok = match self.source {
            TransferSource::Workspace | TransferSource::Container => valid_path(path),
            TransferSource::Attachment => {
                self.direction == Direction::Push
                    && !path.is_empty()
                    && path.len() <= 256
                    && path
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            }
            TransferSource::Output => {
                path.len() == 64 && path.bytes().all(|b| b.is_ascii_hexdigit())
            }
        };
        source_ok
            && valid_path(&self.destination)
            && !self.thread_id.is_empty()
            && self.thread_id.trim() == self.thread_id
    }
}

pub(crate) async fn record_launch(
    host: &impl Host,
    caller: &str,
    target: &SessionMeta,
) -> Result<(), HostError> {
    let Ok(owner) = session(host, caller).await else {
        return Ok(());
    };
    let row = json!({"namespace":LAUNCHES,"key":target.id,
        "value":{"zone_id":target.zone_id,"caller":caller,"owner_created":owner.created_at_ms,"created":target.created_at_ms}});
    call_void(host, services::STORAGE, "kv_put", &row).await
}

async fn session(host: &impl Host, id: &str) -> Result<SessionMeta, HostError> {
    let res: GetSessionRes =
        call_json(host, services::SESSION, "get_session", &json!({"id":id})).await?;
    res.session
        .filter(|s| s.id == id && !s.archived)
        .ok_or_else(denied)
}

async fn authorize(host: &impl Host, caller: &str, peer: &str) -> Result<(), HostError> {
    if caller.trim().is_empty() || caller == peer {
        return Err(denied());
    }
    let owner = session(host, caller).await?;
    let key = json!({"namespace":LAUNCHES,"key":peer});
    let grant: KvGetRes = call_json(host, services::STORAGE, "kv_get", &key).await?;
    let row = grant.value.unwrap_or_default();
    let launched = row["caller"] == caller && row["owner_created"] == owner.created_at_ms;
    let cloud = host.has_peer_threads();
    if cloud && launched {
        return crate::threads::authorize_zone(
            host,
            caller,
            row["zone_id"].as_str().ok_or_else(denied)?,
            "orchestration.transfer_file",
        )
        .await;
    }
    let target = session(host, peer).await?;
    crate::threads::authorize_zone(host, caller, &target.zone_id, "orchestration.transfer_file")
        .await?;
    if target.is_subagent() {
        if target.parent_session_id.as_deref() != Some(caller) {
            return Err(denied());
        }
        if cloud {
            return Ok(());
        }
    } else if !launched || row["created"] != target.created_at_ms {
        return Err(denied());
    }
    for id in [caller, peer] {
        let req = json!({"session_id":id});
        let runtime: ThreadRuntimeRes =
            call_json(host, services::RUNTIMES, "get_thread_runtime", &req).await?;
        if runtime.session_id != id || runtime.runtime_id != "local" {
            return Err(denied());
        }
    }
    Ok(())
}

async fn attachment_path(host: &impl Host, caller: &str, id: &str) -> Result<String, HostError> {
    let mut after = 0;
    loop {
        let req = json!({"session_id":caller,"after_seq":after,"limit":64});
        let page: GetEventsRes = call_json(host, services::SESSION, "get_events", &req).await?;
        if page.events.iter().any(|event| {
            event.session_id == caller
                && event.kind == "user_message"
                && ["attachments", "images"].iter().any(|key| {
                    event.payload[key]
                        .as_array()
                        .is_some_and(|files| files.iter().any(|file| file["id"] == id))
                })
        }) {
            break;
        }
        after = page
            .events
            .last()
            .map(|e| e.seq)
            .filter(|seq| *seq > after)
            .ok_or_else(denied)?;
    }
    let req = json!({"session_id":caller, "id":id});
    if !host.has_peer_threads() {
        let meta: nacho_contracts::file_store::AttachmentMeta =
            call_json(host, services::FILE_STORE, "get_meta", &req).await?;
        if meta.id != id || (meta.scope_id != caller && meta.scope_id != "default") {
            return Err(denied());
        }
    }
    let file: ResolveForSessionRes =
        call_json(host, services::FILE_STORE, "resolve_for_session", &req).await?;
    file.session_path
        .filter(|_| file.size_bytes <= MAX_FILE_BYTES)
        .ok_or_else(|| HostError::new("file_unavailable", "Session attachment not materialized"))
}

pub(crate) async fn run(host: &impl Host, caller: &str, args: Value) -> Result<Value, HostError> {
    let mut transfer: FileTransfer = decode(args)?;
    if !transfer.valid() {
        return Err(HostError::new(
            "invalid_request",
            "Invalid transfer path, source ID or direction",
        ));
    }
    authorize(host, caller, &transfer.thread_id).await?;
    if transfer.source == TransferSource::Attachment {
        transfer.source_path = attachment_path(host, caller, &transfer.source_path).await?;
    }
    let (source, target) = match transfer.direction {
        Direction::Push => (caller, transfer.thread_id.as_str()),
        Direction::Pull => (transfer.thread_id.as_str(), caller),
    };
    let size: u64 = if host.has_peer_threads() {
        let input = json!({"caller":caller,"transfer":transfer});
        call_json(host, services::EXEC, "transfer_thread_file", &input).await?
    } else {
        local(host, source, target, &transfer).await?
    };
    if size > MAX_OUTPUT_FILE_BYTES {
        return Err(HostError::new("file_too_large", "Transfer exceeds 512 MiB"));
    }
    Ok(
        json!({"thread_id":transfer.thread_id,"direction":transfer.direction,
        "destination":transfer.destination,"size_bytes":size}),
    )
}

async fn root(host: &impl Host, session: &str) -> Result<String, HostError> {
    let req = json!({"session_id":session});
    let res: SessionProjectRes =
        call_json(host, services::PROJECTS, "get_bound_session_project", &req).await?;
    res.project
        .map(|p| p.root_path)
        .filter(|p| !p.is_empty() && res.session_id == session)
        .ok_or_else(|| HostError::new("no_workspace", "A bound local workspace is required"))
}

async fn local(
    host: &impl Host,
    source: &str,
    target: &str,
    transfer: &FileTransfer,
) -> Result<u64, HostError> {
    let path = &transfer.source_path;
    let input = match transfer.source {
        TransferSource::Output => {
            let req = json!({"session_id":source,"id":path});
            let file: FileDownload =
                call_json(host, services::TOOLS, "read_attachment", &req).await?;
            let DownloadContent::BytesBase64(data) = file.content else {
                return Err(denied());
            };
            json!({"bytes_base64":data,"size_bytes":file.file.size_bytes})
        }
        TransferSource::Attachment => {
            let p = std::path::Path::new(path);
            let parent = p.parent().filter(|p| p.is_absolute()).ok_or_else(denied)?;
            json!({"root":parent,"path":p.file_name().and_then(|s| s.to_str()).ok_or_else(denied)?})
        }
        _ => json!({"root":root(host, source).await?,"path":path}),
    };
    let req = json!({"source":input,"root":root(host, target).await?,"path":transfer.destination});
    call_json(host, services::FS_LOCAL, "copy_bytes", &req).await
}
