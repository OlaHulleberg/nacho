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

pub(crate) const METADATA_KEY: &str = "attachment";
pub(crate) const METADATA_NAMESPACE: &str = "input_attachment_meta";

const CLEAR_METADATA: &str = "DELETE FROM kv WHERE namespace = ? AND instr(key, ?) = 1";

fn encode_metadata(file: &AttachmentRef) -> Result<String, KernelError> {
    use std::fmt::Write;
    let raw = serde_json::to_string(file).map_err(|_| failed("Invalid attachment metadata"))?;
    let mut encoded = String::with_capacity(raw.len());
    for unit in raw.encode_utf16() {
        if (0x20..0x7f).contains(&unit) {
            encoded.push(unit as u8 as char);
        } else {
            write!(encoded, "\\u{unit:04X}").map_err(|_| failed("Invalid attachment metadata"))?;
        }
    }
    Ok(encoded)
}

fn decode_metadata(fields: &std::collections::HashMap<String, String>) -> Option<AttachmentRef> {
    serde_json::from_str(fields.get(METADATA_KEY)?).ok()
}

fn stored_metadata(
    size: u64,
    r2_meta: Option<AttachmentRef>,
    fallback: impl FnOnce() -> Result<Option<AttachmentRef>, KernelError>,
) -> Result<AttachmentRef, KernelError> {
    let file = match r2_meta {
        Some(file) => Some(file),
        None => fallback()?,
    };
    file.filter(|file| file.size_bytes == size)
        .ok_or_else(|| failed("Missing or inconsistent attachment metadata"))
}

fn head_is_valid(size: u64, r2_meta: Option<AttachmentRef>, file: &AttachmentRef) -> bool {
    size == file.size_bytes && r2_meta.is_none_or(|meta| meta == *file)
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
    let name = match name.as_str() {
        "" | "." | ".." => "file",
        name => name,
    };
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
        workspace_epoch: None,
        workspace_head_seq: None,
        workspace_deferred: true,
        timeout_ms: 300_000,
        workspace_files: Default::default(),
        compute_tier: None,
        hydration: None,
        logical_session_id: None,
        invocation: None,
        git_handle: None,
    })
}

const MATERIALIZE_FAILURE_PREFIX: &str = "Failed to materialize sandbox attachment: ";

fn script_failure(stderr: &str) -> Option<&str> {
    let reason = stderr
        .lines()
        .last()?
        .strip_prefix(MATERIALIZE_FAILURE_PREFIX)?;
    ((1..=32).contains(&reason.len())
        && reason
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'))
    .then_some(reason)
}

fn materialize_failure(
    exit_code: i32,
    stdout: &str,
    stderr: &str,
    expected: Option<&str>,
) -> Option<String> {
    let reason = if exit_code == 0 {
        if stdout.lines().last() == expected {
            return None;
        }
        "unexpected_output"
    } else {
        script_failure(stderr).unwrap_or("exit")
    };
    Some(format!("exit {exit_code}: {reason}"))
}
