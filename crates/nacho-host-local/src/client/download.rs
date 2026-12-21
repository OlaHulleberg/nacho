use std::path::Path;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use nacho_contracts::file_store::{FileDownload, MAX_OUTPUT_FILE_BYTES};
use nacho_contracts::ui::UiActionReq;
use tokio::io::AsyncWriteExt;

use super::{ClientError, UiTransport};

pub fn suggested_download_name(req: &UiActionReq) -> Option<&str> {
    let name = req.payload.get("name")?.as_str()?;
    (!name.trim().is_empty()
        && !name.trim_start().starts_with('.')
        && !name.contains(['/', '\\', ':'])
        && !name.chars().any(char::is_control)
        && name.len() <= 200)
        .then_some(name)
}

fn invalid() -> ClientError {
    ClientError::Decode("Invalid or incomplete download".into())
}

fn decode(req: &UiActionReq, download: FileDownload) -> Result<Vec<u8>, ClientError> {
    if Some(download.file.name.as_str()) != suggested_download_name(req)
        || req.payload["id"] != download.file.id
        || download.file.size_bytes > MAX_OUTPUT_FILE_BYTES
        || download.bytes_base64.len() != 4 * (download.file.size_bytes as usize).div_ceil(3)
    {
        return Err(invalid());
    }
    let bytes = STANDARD
        .decode(download.bytes_base64)
        .map_err(|_| invalid())?;
    if bytes.len() as u64 != download.file.size_bytes {
        return Err(invalid());
    }
    Ok(bytes)
}

async fn save(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut options = tokio::fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(path).await?;
    let result = async {
        file.write_all(bytes).await?;
        file.flush().await
    }
    .await;
    if result.is_err() {
        drop(file);
        let _ = tokio::fs::remove_file(path).await;
    }
    result
}

impl UiTransport {
    pub async fn save_download(&self, req: &UiActionReq, path: &Path) -> Result<(), ClientError> {
        let mut res = self.dispatch_ui_action(req).await?;
        if !res.ok {
            return Err(ClientError::Kernel(
                res.message.unwrap_or_else(|| "Download failed".into()),
            ));
        }
        let download = res.data.get_mut("download").ok_or_else(invalid)?.take();
        let bytes = decode(req, serde_json::from_value(download)?)?;
        save(path, &bytes)
            .await
            .map_err(|err| ClientError::Kernel(format!("Could not save file: {err}")))
    }
}
