use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use nacho_contracts::exec::{ExecBackendHint, ExecRequest};
use nacho_contracts::file_store::{AttachmentRef, MAX_FILE_BYTES, ResolveForSessionRes};
use nacho_kernel::KernelError;
use sha2::{Digest, Sha256};

use crate::attachment_upload::{PART_BYTES, UploadPart};

#[cfg(target_arch = "wasm32")]
mod r2;
#[cfg(target_arch = "wasm32")]
mod service;
#[cfg(test)]
mod tests;
#[cfg(target_arch = "wasm32")]
pub(crate) use r2::{clear_root, stage};
#[cfg(target_arch = "wasm32")]
pub(crate) use service::FileStore;

fn failed(message: &str) -> KernelError {
    KernelError::plugin("attachment_failed", message)
}

fn digest(value: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(value.as_bytes()))
}

fn prefix(owner: &str) -> String {
    format!("nacho/inputs/v1/{owner}/")
}

fn object_key(owner: &str, session: &str, id: &str) -> String {
    let session = digest(session);
    let file = digest(id);
    format!("{}{session}/{file}", prefix(owner))
}

fn decode_part(part: &UploadPart) -> Result<Vec<u8>, KernelError> {
    let file = &part.file;
    if file.id.is_empty()
        || file.id.len() > 128
        || file.size_bytes > MAX_FILE_BYTES
        || file.name.is_empty()
        || file.name.len() > 200
        || file.mime_type.len() > 256
        || file.mime_type.chars().any(char::is_control)
    {
        return Err(failed("Invalid attachment metadata"));
    }
    let mut offset = 0;
    if let Some(pending) = &part.pending {
        offset = pending.etags.len() as u64 * PART_BYTES;
        if pending.upload_id.is_empty()
            || offset == 0
            || offset >= file.size_bytes
            || pending
                .etags
                .iter()
                .any(|tag| tag.is_empty() || tag.len() > 256)
        {
            return Err(failed("Invalid attachment continuation"));
        }
    }
    let length = (file.size_bytes - offset).min(PART_BYTES);
    if part.bytes_base64.len() as u64 != length.div_ceil(3) * 4 {
        return Err(failed("Incorrect attachment part length"));
    }
    STANDARD
        .decode(&part.bytes_base64)
        .ok()
        .filter(|bytes| bytes.len() as u64 == length)
        .ok_or_else(|| failed("Invalid attachment data"))
}

fn destination(key: &str, file: AttachmentRef) -> ResolveForSessionRes {
    let directory = digest(key);
    let name = file
        .name
        .chars()
        .map(|ch| match ch {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '_' | '.' => ch,
            _ => '_',
        })
        .collect::<String>();
    let name = name.trim_start_matches('.');
    let name = if name.is_empty() { "file" } else { name };
    ResolveForSessionRes {
        session_path: Some(format!("/tmp/nacho-input-{directory}/{name}")),
        name: file.name,
        mime_type: file.mime_type,
        size_bytes: file.size_bytes,
    }
}

fn sandbox_request(
    session: &str,
    url: &str,
    target: &ResolveForSessionRes,
) -> Result<ExecRequest, KernelError> {
    let args = serde_json::to_vec(&(url, &target.session_path, target.size_bytes))
        .map_err(|_| failed("Invalid attachment destination"))?;
    let args = STANDARD.encode(args);
    let script = include_str!("input_files/materialize.py");
    Ok(ExecRequest {
        session_id: session.to_owned(),
        code: format!("python3 -I - {args} <<'NACHO_INPUT'\n{script}\nNACHO_INPUT"),
        language: "shell".to_owned(),
        backend: ExecBackendHint::Container,
        workspace_deferred: true,
        timeout_ms: 120_000,
        workspace_files: Default::default(),
        compute_tier: None,
        hydration: None,
        logical_session_id: None,
        invocation: None,
        git_handle: None,
    })
}
