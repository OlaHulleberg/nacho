use nacho_contracts::file_store::{
    AttachmentMeta, AttachmentRef, GetMetaReq, INLINE_IMAGE_MIMES, MAX_INLINE_IMAGE_BYTES,
    MAX_INLINE_IMAGES, ReadBytesReq, ReadBytesRes,
};
use nacho_contracts::llm::ImageAttachment;
use nacho_contracts::services::FILE_STORE;
use serde_json::Value;

use crate::host::{Host, HostError, call_json, decode, encode};

pub(crate) async fn prepare(
    host: &impl Host,
    method: &str,
    input: &mut Value,
) -> Result<(), HostError> {
    let Some(session) = input["session_id"].as_str().map(str::to_owned) else {
        return Ok(());
    };
    let inline = method == "run_turn" && input["supports_vision"] != false;
    let body = match method {
        "run_turn" | "steer" => input,
        "followups_apply" if matches!(input["op"]["op"].as_str(), Some("add" | "edit")) => {
            &mut input["op"]
        }
        _ => return Ok(()),
    };
    if body["attachments"].as_array().is_none_or(Vec::is_empty) {
        return Ok(());
    }
    let files: Vec<AttachmentRef> = decode(body["attachments"].take())?;
    let mut images: Vec<ImageAttachment> = match body.get_mut("images") {
        Some(value) => decode(value.take())?,
        None => Vec::new(),
    };
    let mut remaining = Vec::new();
    for file in files {
        if images.iter().any(|img| img.id == file.id) {
            continue;
        }
        let meta = checked_meta(host, &session, &file).await?;
        if inline
            && images.len() < MAX_INLINE_IMAGES
            && let Some(image) = read_image(host, meta).await
        {
            images.push(image);
        } else {
            remaining.push(file);
        }
    }
    body["attachments"] = encode(&remaining)?;
    if !images.is_empty() || body.get("images").is_some() {
        body["images"] = encode(&images)?;
    }
    Ok(())
}

fn mime(raw: &str) -> &str {
    raw.split(';').next().unwrap_or_default().trim()
}

async fn checked_meta(
    host: &impl Host,
    session: &str,
    file: &AttachmentRef,
) -> Result<AttachmentMeta, HostError> {
    let req = GetMetaReq {
        id: file.id.clone(),
    };
    let meta: AttachmentMeta = call_json(host, FILE_STORE, "get_meta", &req).await?;
    if meta.id != file.id
        || (meta.scope_id != session && meta.scope_id != "default")
        || meta.name != file.name
        || meta.size_bytes != file.size_bytes
        || !mime(&meta.mime_type).eq_ignore_ascii_case(mime(&file.mime_type))
    {
        return Err(HostError::new(
            "invalid_attachment",
            "Attachment scope or metadata mismatch",
        ));
    }
    Ok(meta)
}

async fn read_image(host: &impl Host, meta: AttachmentMeta) -> Option<ImageAttachment> {
    let kind = mime(&meta.mime_type).to_ascii_lowercase();
    if !(1..=MAX_INLINE_IMAGE_BYTES).contains(&meta.size_bytes)
        || !INLINE_IMAGE_MIMES.contains(&kind.as_str())
    {
        return None;
    }
    let req = ReadBytesReq {
        id: meta.id.clone(),
        max_bytes: meta.size_bytes,
    };
    let read: ReadBytesRes = call_json(host, FILE_STORE, "read_bytes", &req).await.ok()?;
    if read.size_bytes != meta.size_bytes
        || read.bytes_base64.len() as u64 != read.size_bytes.div_ceil(3) * 4
    {
        return None;
    }
    Some(ImageAttachment {
        id: meta.id,
        name: meta.name,
        mime_type: kind,
        size_bytes: meta.size_bytes,
        data_base64: read.bytes_base64,
    })
}
