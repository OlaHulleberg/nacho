use nacho_contracts::file_store::{AttachmentRef, MAX_FILE_BYTES, ReadBytesRes, ReadChunkReq};
use nacho_contracts::services;

use crate::api::{CloudflareConfig, post_json, worker_endpoint};
use crate::attachment_upload::{PART_BYTES, UploadPart, UploadResult};
use crate::decisions::safe_session_id;
use crate::host::{Host, HostError, call_json};

pub(crate) async fn stage(
    host: &impl Host,
    config: &CloudflareConfig,
    session: &str,
    files: &[AttachmentRef],
) -> Result<(), HostError> {
    if files.is_empty() {
        return Ok(());
    }
    let root = crate::profile_sync::root_session_id(host, session).await?;
    if !safe_session_id(&root) || !safe_session_id(session) {
        return Err(HostError::new(
            "attachment_upload",
            "Invalid attachment session",
        ));
    }
    let url = worker_endpoint(config, &root, "attachments");
    for file in files {
        upload(host, config, &url, session, file)
            .await
            .map_err(|error| {
                HostError::new(
                    "attachment_upload",
                    format!("Could not upload {}: {}", file.name, error.message),
                )
            })?;
    }
    Ok(())
}

async fn upload(
    host: &impl Host,
    config: &CloudflareConfig,
    url: &str,
    session: &str,
    file: &AttachmentRef,
) -> Result<(), HostError> {
    if file.size_bytes > MAX_FILE_BYTES {
        return Err(HostError::new(
            "payload_too_large",
            "Attachment exceeds file size limit",
        ));
    }
    let mut pending = None;
    let mut offset = 0;
    loop {
        let length = PART_BYTES.min(file.size_bytes - offset);
        let req = ReadChunkReq {
            session_id: session.to_owned(),
            file: file.clone(),
            offset,
            length,
        };
        let bytes: ReadBytesRes = call_json(host, services::FILE_STORE, "read_chunk", &req).await?;
        if bytes.size_bytes != length || bytes.bytes_base64.len() as u64 != length.div_ceil(3) * 4 {
            return Err(HostError::new(
                "invalid_attachment",
                "Incomplete attachment read",
            ));
        }
        let part = UploadPart {
            session_id: req.session_id,
            file: req.file,
            bytes_base64: bytes.bytes_base64,
            pending,
        };
        offset += length;
        match post_json(host, config, url, &part).await? {
            UploadResult::Continue(next)
                if offset < file.size_bytes
                    && next.etags.len() as u64 == offset / PART_BYTES
                    && !next.upload_id.is_empty() =>
            {
                pending = Some(next);
            }
            UploadResult::Complete(stored) if offset == file.size_bytes && stored == *file => {
                return Ok(());
            }
            _ => {
                return Err(HostError::new(
                    "invalid_response",
                    "Worker did not confirm attachment upload",
                ));
            }
        }
    }
}
