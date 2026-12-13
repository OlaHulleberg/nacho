use nacho_contracts::file_store::{AttachmentRef, MAX_FILE_BYTES};
use serde::Deserialize;
use serde_json::Value;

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
