use nacho_host_local::client::ClientError;
pub use nacho_host_local::client::UiTransport;
#[cfg(feature = "desktop")]
use std::path::{Path, PathBuf};
#[cfg(feature = "desktop")]
use std::time::Instant;

#[cfg(feature = "desktop")]
use base64::Engine as _;
#[cfg(feature = "desktop")]
use base64::engine::general_purpose::STANDARD as BASE64;
#[cfg(feature = "desktop")]
use nacho_contracts::file_store::{AttachmentRef, MAX_FILE_BYTES, PutFileReq};
use nacho_contracts::services;
use nacho_kernel::Payload;
#[cfg(feature = "desktop")]
use tokio::io::AsyncReadExt;
#[cfg(feature = "desktop")]
use tokio::sync::mpsc;

#[cfg(feature = "desktop")]
use crate::client::{FileUpload, upload_file};
#[cfg(feature = "desktop")]
pub use nacho_host_local::client::{LaunchMode, parse_launch_args};

#[cfg(feature = "desktop")]
use crate::app::RefreshSignal;
use crate::{UiBackend, UiFuture};
use nacho_contracts::ui::{UiActionReq, UiActionRes, UiClientContext, UiSnapshot, UiUpdateRes};

impl UiBackend for UiTransport {
    fn get_ui_snapshot(&self, client: UiClientContext) -> UiFuture<'_, UiSnapshot> {
        Box::pin(async move {
            self.get_ui_snapshot_with_context(&client)
                .await
                .map_err(|e| e.to_string())
        })
    }

    fn get_ui_update(
        &self,
        since: Option<u64>,
        client: UiClientContext,
    ) -> UiFuture<'_, UiUpdateRes> {
        Box::pin(async move {
            match self.get_ui_update_with_context(since, &client).await {
                Err(ClientError::Kernel(msg))
                    if msg.contains("unknown_method") || msg.contains("unsupported") =>
                {
                    Ok(UiUpdateRes::Snapshot {
                        snapshot: Box::new(
                            self.get_ui_snapshot_with_context(&client)
                                .await
                                .map_err(|e| e.to_string())?,
                        ),
                    })
                }
                other => other.map_err(|e| e.to_string()),
            }
        })
    }

    fn dispatch_ui_action(
        &self,
        req: UiActionReq,
        client: UiClientContext,
    ) -> UiFuture<'_, UiActionRes> {
        Box::pin(async move {
            self.dispatch_ui_action_with_context(&req, &client)
                .await
                .map_err(|e| e.to_string())
        })
    }
}

pub async fn recovery_notice(transport: &UiTransport) -> Option<String> {
    let kernel = match transport {
        UiTransport::InProcess { kernel } => kernel,
        #[cfg(feature = "desktop")]
        UiTransport::Remote { .. } => return None,
    };
    let request = kernel.call_service(services::KERNEL_CONTROL, "status", Payload::empty());
    let response = tokio::time::timeout(std::time::Duration::from_secs(1), request)
        .await
        .ok()?
        .ok()?;
    let status: serde_json::Value = response.parse_json().ok()?;
    let reports = status.get("plugin_recovery")?.as_array()?;
    let first = reports.first()?.as_str()?.split(':').next()?;
    let count = reports.len();
    Some(if count == 1 {
        format!("Skipped a broken update for {first}. See diagnostics for details.")
    } else {
        format!(
            "Skipped {count} broken plugin updates, including {first}. See diagnostics for details."
        )
    })
}

#[cfg(feature = "desktop")]
pub async fn upload_file_path(
    transport: &UiTransport,
    path: &Path,
    scope_id: &str,
    name: &str,
    mime_type: &str,
) -> Result<AttachmentRef, ClientError> {
    let bytes = read_file_bounded(path).await?;
    upload_file_bytes(
        transport,
        FileUpload {
            scope_id,
            name,
            mime_type,
            bytes,
        },
    )
    .await
}

#[cfg(feature = "desktop")]
pub async fn upload_file_bytes(
    transport: &UiTransport,
    file: FileUpload<'_>,
) -> Result<AttachmentRef, ClientError> {
    match transport {
        UiTransport::InProcess { kernel } => {
            let req = PutFileReq {
                scope_id: file.scope_id.to_owned(),
                name: file.name.to_owned(),
                mime_type: file.mime_type.to_owned(),
                bytes_base64: Some(BASE64.encode(&file.bytes)),
                staged_name: None,
            };
            let input = Payload::json(&req).map_err(|err| ClientError::Decode(err.to_string()))?;
            let payload = kernel
                .call_service(services::FILE_STORE, "put", input)
                .await?;
            payload
                .parse_json()
                .map_err(|err| ClientError::Decode(err.to_string()))
        }
        UiTransport::Remote { client, endpoint } => upload_file(client, endpoint, file).await,
    }
}

#[cfg(feature = "desktop")]
async fn read_file_bounded(path: &Path) -> Result<Vec<u8>, ClientError> {
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|err| ClientError::Network(err.to_string()))?;
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|err| ClientError::Network(err.to_string()))?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(ClientError::Network("file exceeds maximum size".to_owned()));
    }
    Ok(bytes)
}

#[cfg(feature = "desktop")]
pub async fn boot_in_process(
    db_path: Option<PathBuf>,
    safe_mode: bool,
    notify_tx: mpsc::UnboundedSender<RefreshSignal>,
) -> Result<UiTransport, ClientError> {
    nacho_host_local::client::boot_in_process(db_path.as_deref(), safe_mode, move || {
        notify_tx.send(RefreshSignal::Event(Instant::now())).is_ok()
    })
    .await
}

#[cfg(feature = "desktop")]
#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn in_process_session_renders_and_uploads_to_the_mounted_file_store() {
        let (notify_tx, _notify_rx) = mpsc::unbounded_channel();
        let transport = boot_in_process(None, false, notify_tx).await.unwrap();
        let snapshot = transport.get_ui_snapshot().await.unwrap();
        assert!(snapshot.root.is_some());

        let uploaded = upload_file_bytes(
            &transport,
            FileUpload {
                scope_id: "default",
                name: "image.png",
                mime_type: "image/png",
                bytes: b"png-bytes".to_vec(),
            },
        )
        .await
        .unwrap();
        assert_eq!(uploaded.name, "image.png");
        assert_eq!(uploaded.mime_type, "image/png");
        assert_eq!(uploaded.size_bytes, 9);
        assert!(uploaded.id.starts_with("att_"));
        for (name, bytes) in [(".env", vec![]), ("🧰.custom", vec![0, 255, 1])] {
            let mime_type = "application/x-custom";
            let size = bytes.len() as u64;
            let file = FileUpload {
                scope_id: "default",
                name,
                mime_type,
                bytes,
            };
            let uploaded = upload_file_bytes(&transport, file).await.unwrap();
            assert_eq!(uploaded.name, name);
            assert_eq!(uploaded.mime_type, mime_type);
            assert_eq!(uploaded.size_bytes, size);
        }
    }
}
