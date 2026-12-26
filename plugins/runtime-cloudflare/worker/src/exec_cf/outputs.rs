use nacho_contracts::file_store::{MAX_OUTPUT_FILE_BYTES, OutputObject};
use nacho_kernel::{KernelError, Payload};
use serde::Deserialize;
use serde_json::{Value, json};
use worker::{Bucket, MultipartUpload, Object, UploadedPart};

use super::{CfExecRouterPlugin, ExecWorkspaceReq, container_cf, plugin_err, sandbox_service};
use crate::output_ticket::nonce;

const PART_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Deserialize)]
struct Snapshot {
    session_id: String,
    path: String,
    container: bool,
}

#[derive(Deserialize)]
struct Open {
    expires_at_ms: Option<u64>,
    name: String,
    object: OutputObject,
}

#[derive(Deserialize)]
struct Receipt {
    size_bytes: u64,
    etags: Vec<String>,
}

fn failed() -> KernelError {
    plugin_err(
        "attachment_failed",
        "Could not store the file in object storage",
    )
}

pub(super) async fn discard(
    plugin: &CfExecRouterPlugin,
    input: Payload,
) -> Result<Payload, KernelError> {
    let object: OutputObject = input.parse_json()?;
    if !object.key.starts_with(&plugin.tickets.prefix()) {
        return Err(failed());
    }
    let bucket = plugin.env.bucket("NACHO_STORAGE").map_err(|_| failed())?;
    bucket.delete(object.key).await.map_err(|_| failed())?;
    Payload::json(&Value::Null)
}

pub(super) async fn open(
    plugin: &CfExecRouterPlugin,
    input: Payload,
) -> Result<Payload, KernelError> {
    let Open {
        name,
        object,
        expires_at_ms,
    } = input.parse_json()?;
    if !object.key.starts_with(&plugin.tickets.prefix())
        || object.size_bytes > MAX_OUTPUT_FILE_BYTES
        || plugin.env.bucket("NACHO_STORAGE").is_err()
    {
        return Err(failed());
    }
    let (url, token) = plugin
        .tickets
        .issue(json!({"read":object,"name":name,"expires_at_ms":expires_at_ms}))?;
    Payload::json(&format!("{url}/file/{token}"))
}

pub(super) async fn retention(plugin: &CfExecRouterPlugin) -> Result<Payload, KernelError> {
    let policy = crate::account::edge::internal(
        &plugin.env,
        "/internal/output-retention",
        None,
        &Value::Null,
    )
    .await
    .map_err(|_| failed())?;
    Payload::json(policy.get("days").ok_or_else(failed)?)
}

pub(super) async fn snapshot(
    plugin: &CfExecRouterPlugin,
    input: Payload,
) -> Result<Payload, KernelError> {
    let Ok(bucket) = plugin.env.bucket("NACHO_STORAGE") else {
        return Payload::json(&Value::Null);
    };
    let request: Snapshot = input.parse_json()?;
    let key = format!("{}{}", plugin.tickets.prefix(), nonce()?);
    let result = if request.container {
        container(plugin, &bucket, &key, request).await
    } else {
        workspace(plugin, &bucket, &key, request).await
    };
    let object = match result {
        Ok(object) => object,
        Err(err) => {
            let _ = bucket.delete(&key).await;
            return Err(err);
        }
    };
    Payload::json(&OutputObject {
        size_bytes: object.size(),
        etag: object.etag(),
        key,
    })
}

async fn workspace(
    plugin: &CfExecRouterPlugin,
    bucket: &Bucket,
    key: &str,
    req: Snapshot,
) -> Result<Object, KernelError> {
    let request = ExecWorkspaceReq {
        session_id: req.session_id,
        op: "read_files".into(),
        paths: vec![req.path.clone()],
        ..Default::default()
    };
    let mut result = plugin.handle_workspace(request).await?;
    let text = result.files.remove(&req.path).ok_or_else(|| {
        plugin_err(
            "not_found",
            "Not in the workspace. For Linux sandbox files use source=container.",
        )
    })?;
    bucket
        .put(key, text.into_bytes())
        .execute()
        .await
        .map_err(|_| failed())?
        .ok_or_else(failed)
}

async fn container(
    plugin: &CfExecRouterPlugin,
    bucket: &Bucket,
    key: &str,
    mut req: Snapshot,
) -> Result<Object, KernelError> {
    req.session_id = plugin.workspace_session_id(&req.session_id).await;
    match sandbox_service(plugin, &req.session_id).await?.as_deref() {
        Some("service.sandbox.cloudflare") | None => {
            container_cf::snapshot_output(&plugin.env, &req.session_id, &req.path, key)
                .await
                .map_err(|err| plugin_err("attachment_failed", err))?;
            bucket
                .head(key)
                .await
                .map_err(|_| failed())?
                .ok_or_else(failed)
        }
        Some(service) => {
            let upload = bucket
                .create_multipart_upload(key)
                .execute()
                .await
                .map_err(|_| failed())?;
            let result = multipart(plugin, service, &upload, key, req).await;
            match result {
                Ok(receipt) if receipt.size_bytes == 0 => {
                    let _ = upload.abort().await;
                    bucket
                        .put(key, Vec::<u8>::new())
                        .execute()
                        .await
                        .map_err(|_| failed())?
                        .ok_or_else(failed)?;
                    verified_head(bucket, key, 0).await
                }
                Ok(receipt) => complete(bucket, key, upload, receipt).await,
                Err(err) => {
                    let _ = upload.abort().await;
                    Err(err)
                }
            }
        }
    }
}

async fn multipart(
    plugin: &CfExecRouterPlugin,
    service: &str,
    upload: &MultipartUpload,
    key: &str,
    req: Snapshot,
) -> Result<Receipt, KernelError> {
    let ctx = plugin.mounted_ctx().ok_or_else(failed)?;
    let (url, token) = plugin.tickets.issue(json!({
        "write": {"key":key, "upload_id":upload.upload_id().await}
    }))?;
    let request = Payload::json(&json!({
        "session_id":req.session_id, "path":req.path, "url":url, "token":token,
        "part_bytes":PART_BYTES, "limit":MAX_OUTPUT_FILE_BYTES
    }))?;
    let response = ctx.call_service(service, "upload_output", request).await;
    plugin.tickets.revoke(&token);
    let receipt: Receipt = response?.parse_json()?;
    if receipt.size_bytes > MAX_OUTPUT_FILE_BYTES
        || receipt.size_bytes.div_ceil(PART_BYTES) != receipt.etags.len() as u64
        || receipt
            .etags
            .iter()
            .any(|tag| tag.is_empty() || tag.len() > 256)
    {
        return Err(failed());
    }
    Ok(receipt)
}

async fn complete(
    bucket: &Bucket,
    key: &str,
    upload: MultipartUpload,
    receipt: Receipt,
) -> Result<Object, KernelError> {
    let id = upload.upload_id().await;
    let parts = receipt
        .etags
        .into_iter()
        .enumerate()
        .map(|(i, etag)| UploadedPart::new((i + 1) as u16, etag));
    match upload.complete(parts).await {
        Ok(_) => verified_head(bucket, key, receipt.size_bytes).await,
        Err(_) => {
            if let Ok(pending) = bucket.resume_multipart_upload(key, id) {
                let _ = pending.abort().await;
            }
            Err(failed())
        }
    }
}

async fn verified_head(bucket: &Bucket, key: &str, size: u64) -> Result<Object, KernelError> {
    bucket
        .head(key)
        .await
        .map_err(|_| failed())?
        .filter(|object| object.size() == size)
        .ok_or_else(failed)
}
