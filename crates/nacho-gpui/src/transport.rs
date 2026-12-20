use std::path::{Path, PathBuf};
use std::time::Instant;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use nacho_contracts::file_store::{AttachmentRef, MAX_FILE_BYTES, PutFileReq};
use nacho_contracts::services;
use nacho_kernel::Payload;
use tokio::io::AsyncReadExt;
use tokio::sync::mpsc;

use crate::client::{ClientError, FileUpload, upload_file};
pub use nacho_host_local::client::{LaunchMode, UiTransport, parse_launch_args};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshSignal {
    Event(Instant),
    ActionStarted(Instant),
    ActionFinished { snapshot_started: Instant },
}

pub async fn recovery_notice(transport: &UiTransport) -> Option<String> {
    let UiTransport::InProcess { kernel } = transport else {
        return None;
    };
    let request = kernel.call_service(services::KERNEL_CONTROL, "status", Payload::empty());
    let response =
        tokio::time::timeout(std::time::Duration::from_secs(1), request).await.ok()?.ok()?;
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

pub async fn upload_file_path(
    transport: &UiTransport,
    path: &Path,
    scope_id: &str,
    name: &str,
    mime_type: &str,
) -> Result<AttachmentRef, ClientError> {
    let bytes = read_file_bounded(path).await?;
    upload_file_bytes(transport, FileUpload { scope_id, name, mime_type, bytes }).await
}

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
            let payload = kernel.call_service(services::FILE_STORE, "put", input).await?;
            payload.parse_json().map_err(|err| ClientError::Decode(err.to_string()))
        }
        UiTransport::Remote { client, endpoint } => upload_file(client, endpoint, file).await,
    }
}

async fn read_file_bounded(path: &Path) -> Result<Vec<u8>, ClientError> {
    let file =
        tokio::fs::File::open(path).await.map_err(|err| ClientError::Network(err.to_string()))?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::EndpointKind;

    #[test]
    fn parses_cli_launch_modes() {
        assert_eq!(
            parse_launch_args(["--memory".to_owned()]),
            LaunchMode::InProcess { db_path: None, safe_mode: false }
        );
        assert_eq!(
            parse_launch_args(["--db", "/tmp/test.db", "--safe-mode"].map(str::to_owned)),
            LaunchMode::InProcess { db_path: Some(PathBuf::from("/tmp/test.db")), safe_mode: true }
        );
        assert_eq!(
            parse_launch_args(["--remote", "http://127.0.0.1:7420/rpc"].map(str::to_owned)),
            LaunchMode::Remote(EndpointKind::Local("http://127.0.0.1:7420/rpc".to_owned()))
        );
        let default_mode = parse_launch_args(Vec::<String>::new());
        assert!(matches!(default_mode, LaunchMode::InProcess { .. }));
    }

    #[tokio::test]
    async fn boots_in_process_and_reads_ui_snapshot_without_tcp() {
        let (notify_tx, _notify_rx) = mpsc::unbounded_channel();
        let transport = boot_in_process(None, false, notify_tx).await.unwrap();
        transport.get_ui_snapshot().await.unwrap();
    }

    #[tokio::test]
    async fn in_process_upload_uses_mounted_local_file_store() {
        let (notify_tx, _notify_rx) = mpsc::unbounded_channel();
        let transport = boot_in_process(None, false, notify_tx).await.unwrap();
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
    }

    fn temp_file(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!("nacho-gpui-{label}-{}", std::process::id()))
    }

    #[tokio::test]
    async fn read_file_bounded_reads_small_files() {
        let path = temp_file("small");
        std::fs::write(&path, b"hello").unwrap();
        let bytes = read_file_bounded(&path).await.unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(bytes, b"hello");
    }

    #[tokio::test]
    async fn read_file_bounded_rejects_files_over_the_limit() {
        let path = temp_file("huge");
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(MAX_FILE_BYTES + 1).unwrap();
        let result = read_file_bounded(&path).await;
        let _ = std::fs::remove_file(&path);
        assert!(matches!(result, Err(ClientError::Network(_))));
    }
}
