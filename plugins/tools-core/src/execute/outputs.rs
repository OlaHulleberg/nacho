pub(crate) mod retention;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use nacho_contracts::exec::ExecWorkspaceReq;
use nacho_contracts::file_store::{
    AttachmentRef, DownloadContent, FileDownload, MAX_INLINE_OUTPUT_BYTES, MAX_OUTPUT_FILE_BYTES,
    OutputObject, ReadBytesRes, ReadOutputFileReq,
};
use nacho_contracts::services;
use nacho_contracts::session::AppendEventReq;
use nacho_contracts::storage::{KvComparePutReq, KvGetReq, KvGetRes, KvPutReq};
use nacho_contracts::tools::{InvokeToolReq, InvokeToolRes};
use nacho_contracts::workspace::ReadFileReq;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::host::{Host, HostError, call_json, call_void, decode, encode};

const NAMESPACE: &str = "tool_outputs_v1";
const CHUNK: usize = 512 * 1024;

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Source {
    #[default]
    Workspace,
    Container,
}

#[derive(Deserialize)]
struct Args {
    path: String,
    #[serde(default)]
    source: Source,
}

pub(super) fn filename(path: &str) -> Result<&str, HostError> {
    let name = path.rsplit('/').next().unwrap_or_default();
    if path.len() > 1024
        || name.len() > 200
        || path.trim() != path
        || name.trim() != name
        || path.contains(['\\', ':'])
        || path.chars().any(char::is_control)
        || path.split('/').any(|p| p.is_empty() || p.starts_with('.'))
    {
        return Err(HostError::new(
            "invalid_path",
            "Use a non-hidden workspace-relative file path",
        ));
    }
    Ok(name)
}

pub(super) fn mime(name: &str) -> &'static str {
    match name
        .rsplit_once('.')
        .map_or("", |(_, extension)| extension)
        .to_ascii_lowercase()
        .as_str()
    {
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "zip" => "application/zip",
        "csv" => "text/csv",
        "json" => "application/json",
        "md" => "text/markdown",
        "txt" => "text/plain",
        _ => "application/octet-stream",
    }
}

fn too_large() -> HostError {
    HostError::new(
        "file_too_large",
        "Inline attachments must be 4 MiB or smaller. Use a cloud sandbox with object storage for larger files.",
    )
}

fn unavailable() -> HostError {
    HostError::new("file_unavailable", "Attachment missing or incomplete")
}

fn checked_bytes(data: ReadBytesRes) -> Result<Vec<u8>, HostError> {
    if data.size_bytes > MAX_INLINE_OUTPUT_BYTES
        || data.bytes_base64.len() > 4 * (MAX_INLINE_OUTPUT_BYTES as usize).div_ceil(3)
    {
        return Err(too_large());
    }
    let bytes = STANDARD
        .decode(data.bytes_base64)
        .map_err(|_| unavailable())?;
    if data.size_bytes != bytes.len() as u64 {
        return Err(unavailable());
    }
    Ok(bytes)
}

pub(super) async fn local_bytes(
    host: &impl Host,
    req: &ReadFileReq,
) -> Result<Option<ReadBytesRes>, HostError> {
    let Some(project) = super::project_info(host, &req.session_id).await else {
        return Ok(None);
    };
    let local = json!({"root": project.root_path, "path": req.path});
    match call_json(host, services::FS_LOCAL, "read_bytes", &local).await {
        Ok(data) => Ok(Some(data)),
        Err(err) if super::service_unavailable(&err, services::FS_LOCAL) => Ok(None),
        Err(err) => Err(err),
    }
}

async fn workspace(host: &impl Host, req: &ReadFileReq) -> Result<Vec<u8>, HostError> {
    if let Some(data) = local_bytes(host, req).await? {
        return checked_bytes(data);
    }
    let request = ExecWorkspaceReq {
        session_id: req.session_id.clone(),
        op: "read_files".into(),
        paths: vec![req.path.clone()],
        ..Default::default()
    };
    let content = match super::exec_workspace(host, &request).await? {
        Some(mut result) => result.files.remove(&req.path).ok_or_else(|| {
            HostError::new(
                "not_found",
                "Not in the workspace. For Linux sandbox files use source=container.",
            )
        })?,
        None => super::read_workspace(host, &req.session_id, &req.path).await?,
    };
    Ok(content.into_bytes())
}

fn file_id(session: &str, name: &str, bytes: &[u8], expires: Option<u64>) -> String {
    let salted;
    let name = if let Some(ms) = expires {
        salted = format!("{}\0{name}", ms / retention::DAY);
        &salted
    } else {
        name
    };
    let digest = Sha256::new()
        .chain_update((session.len() as u64).to_be_bytes())
        .chain_update(session)
        .chain_update(name)
        .chain_update([0])
        .chain_update(bytes)
        .finalize();
    use std::fmt::Write as _;
    let mut id = String::with_capacity(64);
    for byte in digest {
        let _ = write!(id, "{byte:02x}");
    }
    id
}

async fn put(host: &impl Host, key: String, value: Value) -> Result<(), HostError> {
    let req = KvPutReq {
        namespace: NAMESPACE.into(),
        key,
        value,
    };
    call_void(host, services::STORAGE, "kv_put", &req).await
}

async fn get(host: &impl Host, key: String) -> Result<Value, HostError> {
    let req = KvGetReq {
        namespace: NAMESPACE.into(),
        key,
    };
    let res: KvGetRes = call_json(host, services::STORAGE, "kv_get", &req).await?;
    res.value.ok_or_else(unavailable)
}

async fn save(
    host: &impl Host,
    session: &str,
    name: &str,
    bytes: &[u8],
    expires: u64,
) -> Result<(AttachmentRef, u64), HostError> {
    if bytes.len() as u64 > MAX_INLINE_OUTPUT_BYTES {
        return Err(too_large());
    }
    let file = AttachmentRef {
        id: file_id(session, name, bytes, Some(expires)),
        name: name.into(),
        mime_type: mime(name).into(),
        size_bytes: bytes.len() as u64,
    };
    let key = format!("{session}:{}", file.id);
    for (index, chunk) in bytes.chunks(CHUNK).enumerate() {
        put(
            host,
            format!("{key}:{index}"),
            Value::String(STANDARD.encode(chunk)),
        )
        .await?;
    }
    publish(host, session, file, None, expires).await
}

async fn publish(
    host: &impl Host,
    session: &str,
    file: AttachmentRef,
    object: Option<OutputObject>,
    expires: u64,
) -> Result<(AttachmentRef, u64), HostError> {
    let key = format!("{session}:{}", file.id);
    let mut metadata = encode(&file)?;
    metadata["object"] = encode(&object)?;
    metadata["expires_at_ms"] = json!(expires);
    metadata["holders"] = json!([session]);
    let request = KvComparePutReq {
        expected: None,
        write: KvPutReq {
            namespace: NAMESPACE.into(),
            key: key.clone(),
            value: metadata,
        },
    };
    let stored: bool = call_json(host, services::STORAGE, "kv_compare_put", &request).await?;
    let deadline = if stored {
        expires
    } else {
        let mut existing = get(host, key.clone()).await?;
        if let Some(object) = object {
            let original: OutputObject = decode(existing["object"].take())?;
            if original.key != object.key {
                call_void(host, services::EXEC, "discard_output", &object).await?;
            }
            if original.size_bytes != object.size_bytes || original.etag != object.etag {
                return Err(unavailable());
            }
        }
        retention::check(&existing)?.ok_or_else(unavailable)?
    };
    retention::track(host, &key, deadline).await?;
    Ok((file, deadline))
}

async fn snapshot(
    host: &impl Host,
    req: &ReadFileReq,
    name: &str,
    source: Source,
) -> Result<(AttachmentRef, u64), HostError> {
    let input = json!({
        "session_id": req.session_id, "path": req.path,
        "container": matches!(source, Source::Container)
    });
    let days = retention::days(host).await?;
    let remote = match call_json::<_, _, Option<OutputObject>>(
        host,
        services::EXEC,
        "snapshot_output",
        &input,
    )
    .await
    {
        Ok(object) => object,
        Err(err) if super::exec_workspace_unavailable(&err) => None,
        Err(err) => return Err(err),
    };
    let expires = retention::now() + days * retention::DAY;
    if let Some(object) = remote {
        if object.size_bytes > MAX_OUTPUT_FILE_BYTES
            || object.etag.is_empty()
            || object.key.is_empty()
        {
            return Err(unavailable());
        }
        let file = AttachmentRef {
            id: file_id(
                &req.session_id,
                &format!("\0{name}"),
                object.etag.as_bytes(),
                Some(expires),
            ),
            name: name.into(),
            mime_type: mime(name).into(),
            size_bytes: object.size_bytes,
        };
        return publish(host, &req.session_id, file, Some(object), expires).await;
    }
    let bytes = match source {
        Source::Workspace => workspace(host, req).await?,
        Source::Container => {
            checked_bytes(call_json(host, services::EXEC, "read_container_file", req).await?)?
        }
    };
    save(host, &req.session_id, name, &bytes, expires).await
}

pub(crate) async fn attach(
    host: &impl Host,
    request: &InvokeToolReq,
) -> Result<InvokeToolRes, HostError> {
    let args: Args = super::decode_args(&request.arguments)?;
    let path = args.path.strip_prefix("./").unwrap_or(&args.path);
    let name = filename(path)?;
    let req = ReadFileReq {
        session_id: request.session_id.clone(),
        path: path.into(),
    };
    let (file, expires) = snapshot(host, &req, name, args.source).await?;
    let mut payload = encode(&file)?;
    payload["expires_at_ms"] = json!(expires);
    payload["session_id"] = json!(req.session_id);
    if let Some(id) = request
        .invocation
        .as_ref()
        .and_then(|inv| inv.call_id.as_ref())
    {
        payload["call_id"] = json!(id);
    }
    let event = AppendEventReq {
        session_id: req.session_id,
        kind: "assistant_attachment".into(),
        payload,
    };
    call_void(host, services::SESSION, "append_event", &event).await?;
    Ok(InvokeToolRes {
        ok: true,
        summary: format!("Attached {name} ({} bytes)", file.size_bytes),
        output: String::new(),
        file_path: Some(req.path),
        additions: 0,
        deletions: 0,
        backend_used: None,
        exit_code: None,
        images: Vec::new(),
        pending: None,
    })
}

pub(crate) async fn download(host: &impl Host, req: ReadOutputFileReq) -> Result<Value, HostError> {
    if req.id.len() != 64 || !req.id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(unavailable());
    }
    let key = format!("{}:{}", req.session_id, req.id);
    let mut metadata = get(host, key.clone()).await?;
    let expires = retention::check(&metadata)?;
    let object = metadata["object"].take();
    let file: AttachmentRef = decode(metadata)?;
    if file.size_bytes > MAX_OUTPUT_FILE_BYTES
        || file.id != req.id
        || filename(&file.name)? != file.name
    {
        return Err(unavailable());
    }
    if !object.is_null() {
        let object: OutputObject = decode(object)?;
        if object.size_bytes != file.size_bytes {
            return Err(unavailable());
        }
        let input = json!({"object":object, "name":file.name,"expires_at_ms":expires});
        let url: String = call_json(host, services::EXEC, "open_output", &input).await?;
        return encode(&FileDownload {
            file,
            content: DownloadContent::DownloadUrl(url),
        });
    }
    if file.size_bytes > MAX_INLINE_OUTPUT_BYTES {
        return Err(unavailable());
    }
    let mut bytes = Vec::with_capacity(file.size_bytes as usize);
    for index in 0..(file.size_bytes as usize).div_ceil(CHUNK) {
        let part: String = decode(get(host, format!("{key}:{index}")).await?)?;
        let size = (file.size_bytes as usize - index * CHUNK).min(CHUNK);
        let chunk = checked_bytes(ReadBytesRes {
            bytes_base64: part,
            size_bytes: size as u64,
        })?;
        bytes.extend(chunk);
    }
    if file_id(&req.session_id, &file.name, &bytes, expires) != file.id {
        return Err(unavailable());
    }
    encode(&FileDownload {
        file,
        content: DownloadContent::BytesBase64(STANDARD.encode(bytes)),
    })
}
