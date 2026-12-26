use nacho_contracts::file_store::{AttachmentRef, MAX_FILE_BYTES};
use serde::Deserialize;
use serde_json::Value;

pub(super) async fn download(
    host: &impl crate::host::Host,
    payload: &Value,
) -> nacho_contracts::ui::UiActionRes {
    use crate::{host::call_json, runtime};
    use nacho_contracts::file_store::{FileDownload, ReadOutputFileReq};

    if payload.get("followup_id").is_some() {
        return match followup_download(host, payload).await {
            Some(download) => super::done(serde_json::json!({"download":download})),
            None => super::failed("Queued file unavailable.".into()),
        };
    }
    if payload.get("history_image").is_some() {
        return match crate::events::tool_images::download(host, payload).await {
            Some(download) => super::done(serde_json::json!({"download":download})),
            None => super::failed("Image unavailable in this conversation.".into()),
        };
    }
    let Ok(req) = ReadOutputFileReq::deserialize(payload) else {
        return super::failed("Invalid file reference.".into());
    };
    if payload["expires_at_ms"]
        .as_u64()
        .is_some_and(|ms| ms <= crate::events::subagents::now_ms())
    {
        return super::failed("This attachment has expired.".into());
    }
    let origin = host
        .call(
            nacho_contracts::services::STORAGE,
            "kv_get",
            serde_json::json!({
                "namespace":"session_output_origins","key":req.session_id
            }),
        )
        .await
        .unwrap_or_default();
    let target = if let Some(id) = origin["value"][0].as_str() {
        runtime::resolve(&runtime::list(host).await, id)
    } else {
        runtime::view(host, Some(&req.session_id)).await.active
    };
    let service = if target.id == runtime::DEFAULT_ID {
        nacho_contracts::services::TOOLS
    } else {
        &target.service
    };
    if service.is_empty() || !target.enabled {
        return super::failed(
            "Reconnect the original thread’s runtime to download this file.".into(),
        );
    }
    let response: Result<FileDownload, _> = call_json(host, service, "read_attachment", &req).await;
    match response {
        Ok(download) if download.file.id == req.id && payload["name"] == download.file.name => {
            super::done(serde_json::json!({"download":download}))
        }
        _ => super::failed(
            "File unavailable. Check this thread’s runtime connection and try again.".into(),
        ),
    }
}

async fn followup_download(
    host: &impl crate::host::Host,
    payload: &Value,
) -> Option<nacho_contracts::file_store::FileDownload> {
    use nacho_contracts::agent::{FollowUpListReq, FollowUpListRes};
    use nacho_contracts::file_store::{
        DownloadContent, FileDownload, INLINE_IMAGE_MIMES, MAX_INLINE_IMAGE_BYTES,
        MAX_INLINE_OUTPUT_BYTES, ReadBytesRes,
    };
    let session_id = payload["session_id"].as_str()?;
    let item_id = payload["followup_id"].as_str()?;
    let selected = crate::state::load(host).await.ok()?.selected_session_id;
    if selected.as_deref() != Some(session_id) {
        return None;
    }
    let file = AttachmentRef::deserialize(payload).ok()?;
    let limit = if INLINE_IMAGE_MIMES.contains(&file.mime_type.to_ascii_lowercase().as_str()) {
        MAX_INLINE_IMAGE_BYTES
    } else {
        MAX_INLINE_OUTPUT_BYTES
    };
    if file.size_bytes > limit {
        return None;
    }
    let list: FollowUpListRes = crate::runtime::turn_call(
        host,
        session_id,
        "followups_read",
        &FollowUpListReq {
            session_id: session_id.into(),
        },
    )
    .await
    .ok()?;
    if !list
        .items
        .iter()
        .any(|item| item.id == item_id && item.attachments.contains(&file))
    {
        return None;
    }
    let read: ReadBytesRes = crate::host::call_json(
        host,
        nacho_contracts::services::FILE_STORE,
        "read_bytes",
        &serde_json::json!({"id": file.id, "session_id": session_id, "max_bytes": file.size_bytes}),
    )
    .await
    .ok()?;
    if read.size_bytes != file.size_bytes
        || read.bytes_base64.len() as u64 != file.size_bytes.div_ceil(3) * 4
    {
        return None;
    }
    Some(FileDownload {
        file,
        content: DownloadContent::BytesBase64(read.bytes_base64),
    })
}

pub(super) fn prompt_attachments(payload: &Value) -> Vec<AttachmentRef> {
    payload
        .get("attachments")
        .and_then(|value| Vec::<AttachmentRef>::deserialize(value).ok())
        .unwrap_or_default()
}

pub(super) fn validate(payload: &Value) -> Result<(), &'static str> {
    if let Some(files) = payload.get("attachments").filter(|v| !v.is_null()) {
        let files = Vec::<AttachmentRef>::deserialize(files)
            .map_err(|_| "File upload incomplete. Remove the file and attach it again.")?;
        if files.iter().any(|file| {
            file.id.trim().is_empty()
                || file.name.trim().is_empty()
                || file.size_bytes > MAX_FILE_BYTES
        }) {
            return Err("File unavailable or too large. Remove it and try again.");
        }
    }
    if let Some(images) = payload.get("images").filter(|v| !v.is_null()) {
        let images = Vec::<InlineImage>::deserialize(images)
            .map_err(|_| "Image incomplete. Remove it and paste it again.")?;
        if images.iter().any(|image| !image.supported()) {
            return Err("Attach a PNG, JPEG, WebP or GIF image up to 10 MB.");
        }
    }
    Ok(())
}

#[derive(Deserialize)]
struct InlineImage<'a> {
    id: &'a str,
    name: &'a str,
    mime_type: &'a str,
    size_bytes: u64,
    data_base64: &'a str,
}

impl InlineImage<'_> {
    fn supported(&self) -> bool {
        matches!(
            self.mime_type,
            "image/png" | "image/jpeg" | "image/webp" | "image/gif"
        ) && (1..=10 * 1024 * 1024).contains(&self.size_bytes)
            && !self.data_base64.is_empty()
            && !self.id.trim().is_empty()
            && !self.name.trim().is_empty()
    }
}
