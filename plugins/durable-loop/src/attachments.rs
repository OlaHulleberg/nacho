use nacho_contracts::file_store::{AttachmentRef, ReadBytesRes, ResolveForSessionRes};
use nacho_contracts::llm::ImageAttachment;

#[cfg(any(target_arch = "wasm32", feature = "native"))]
use nacho_contracts::file_store::ResolveForSessionReq;
#[cfg(any(target_arch = "wasm32", feature = "native"))]
use nacho_contracts::services;

#[cfg(any(target_arch = "wasm32", feature = "native"))]
use crate::host::{Host, HostError, call_json};

pub use nacho_contracts::file_store::{MAX_INLINE_IMAGE_BYTES, MAX_INLINE_IMAGES};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAttachmentInput {
    pub attachment: AttachmentRef,
    pub resolved: Option<ResolveForSessionRes>,
    pub bytes: Option<ReadBytesRes>,
}

pub fn format_file_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        let mb = (bytes as f64) / (1024.0 * 1024.0);
        format!("{mb:.1} MB")
    } else if bytes >= 1024 {
        let kb = bytes.div_ceil(1024);
        format!("{kb} KB")
    } else {
        format!("{bytes} B")
    }
}

pub fn append_attachment_suffix(text: &str, suffix: &str) -> String {
    if suffix.is_empty() {
        return text.to_owned();
    }
    if text.is_empty() {
        return suffix.to_owned();
    }
    format!("{text}\n\n{suffix}")
}

pub fn normalized_mime(mime: &str) -> &str {
    mime.split(';').next().unwrap_or(mime).trim()
}

pub fn is_inline_image_mime(mime: &str) -> bool {
    nacho_contracts::file_store::INLINE_IMAGE_MIMES
        .iter()
        .any(|kind| normalized_mime(mime).eq_ignore_ascii_case(kind))
}

pub fn needs_inline_image_bytes(
    attachment: &AttachmentRef,
    supports_vision: bool,
    current_images: usize,
) -> bool {
    supports_vision
        && current_images < MAX_INLINE_IMAGES
        && is_inline_image_mime(&attachment.mime_type)
        && attachment.size_bytes > 0
        && attachment.size_bytes <= MAX_INLINE_IMAGE_BYTES
}

pub fn resolve_turn_attachments(
    items: &[ResolvedAttachmentInput],
    supports_vision: bool,
    existing_images: usize,
) -> Result<(String, Vec<ImageAttachment>), String> {
    let mut entries = Vec::new();
    let mut images = Vec::new();
    for item in items {
        if let Some(image) = inline_image(item, supports_vision, existing_images + images.len()) {
            images.push(image);
            continue;
        }
        entries.push(attachment_entry(item)?);
    }
    let suffix = if entries.is_empty() {
        String::new()
    } else {
        format!("[Attachments: {}]", entries.join(", "))
    };
    Ok((suffix, images))
}

fn attachment_entry(item: &ResolvedAttachmentInput) -> Result<String, String> {
    let attachment = &item.attachment;
    let size = format_file_size(attachment.size_bytes);
    let session_path = item
        .resolved
        .as_ref()
        .filter(|res| res.size_bytes == attachment.size_bytes && res.name == attachment.name)
        .and_then(|res| res.session_path.as_deref())
        .filter(|path| !path.trim().is_empty())
        .ok_or_else(|| format!("No matching session file for {}", attachment.name))?;
    Ok(format!("{session_path} ({size}, {})", attachment.mime_type))
}

fn inline_image(
    item: &ResolvedAttachmentInput,
    supports_vision: bool,
    current_images: usize,
) -> Option<ImageAttachment> {
    if !needs_inline_image_bytes(&item.attachment, supports_vision, current_images) {
        return None;
    }
    let data = item.bytes.as_ref()?;
    if data.size_bytes == 0
        || data.size_bytes > MAX_INLINE_IMAGE_BYTES
        || data.bytes_base64.is_empty()
    {
        return None;
    }
    Some(ImageAttachment {
        id: item.attachment.id.clone(),
        name: item.attachment.name.clone(),
        mime_type: normalized_mime(&item.attachment.mime_type).to_owned(),
        size_bytes: data.size_bytes,
        data_base64: data.bytes_base64.clone(),
    })
}

#[cfg(any(target_arch = "wasm32", feature = "native"))]
pub(crate) async fn resolve<H: Host>(
    host: &H,
    session_id: &str,
    attachments: &[AttachmentRef],
    supports_vision: bool,
    images: &mut Vec<ImageAttachment>,
) -> Result<String, HostError> {
    let mut items = Vec::with_capacity(attachments.len());
    let mut planned_images = images.len();
    for attachment in attachments {
        let bytes = if needs_inline_image_bytes(attachment, supports_vision, planned_images) {
            read_one(host, session_id, &attachment.id)
                .await
                .filter(|b| {
                    b.size_bytes == attachment.size_bytes
                        && b.bytes_base64.len() as u64 == b.size_bytes.div_ceil(3) * 4
                })
        } else {
            None
        };
        let resolved = if bytes.is_some() {
            planned_images += 1;
            None
        } else {
            Some(resolve_one(host, session_id, attachment).await?)
        };
        items.push(ResolvedAttachmentInput {
            attachment: attachment.clone(),
            resolved,
            bytes,
        });
    }
    let (suffix, inline) = resolve_turn_attachments(&items, supports_vision, images.len())
        .map_err(|message| HostError::new("attachment_failed", message))?;
    images.extend(inline);
    Ok(suffix)
}

#[cfg(any(target_arch = "wasm32", feature = "native"))]
pub(crate) fn user_payload(
    content: &str,
    images: &[ImageAttachment],
    audio: &[nacho_contracts::llm::AudioAttachment],
    attachments: &[AttachmentRef],
) -> serde_json::Value {
    use serde_json::json;

    let mut payload = json!({"role": "user", "content": content});
    if !audio.is_empty() {
        payload["audio"] = json!(audio);
    }
    if !images.is_empty() {
        payload["images"] = json!(images);
    }
    let files: Vec<_> = attachments
        .iter()
        .filter(|file| !images.iter().any(|image| image.id == file.id))
        .collect();
    if !files.is_empty() {
        payload["attachments"] = json!(files);
    }
    payload
}

#[cfg(any(target_arch = "wasm32", feature = "native"))]
async fn resolve_one<H: Host>(
    host: &H,
    session_id: &str,
    file: &AttachmentRef,
) -> Result<ResolveForSessionRes, HostError> {
    let req = ResolveForSessionReq {
        id: file.id.clone(),
        session_id: session_id.to_owned(),
    };
    call_json(host, services::FILE_STORE, "resolve_for_session", &req)
        .await
        .map_err(|error| {
            HostError::new(
                "attachment_failed",
                format!("Could not resolve {}: {}", file.name, error.message),
            )
        })
}

#[cfg(any(target_arch = "wasm32", feature = "native"))]
async fn read_one<H: Host>(host: &H, session_id: &str, id: &str) -> Option<ReadBytesRes> {
    let req = serde_json::json!({
        "id": id,
        "session_id": session_id,
        "max_bytes": MAX_INLINE_IMAGE_BYTES,
    });
    call_json(host, services::FILE_STORE, "read_bytes", &req)
        .await
        .ok()
}
