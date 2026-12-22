use std::path::Path;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use nacho_contracts::file_store::{
    DownloadContent, FileDownload, MAX_INLINE_OUTPUT_BYTES, MAX_OUTPUT_FILE_BYTES,
};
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

fn io_error(err: std::io::Error) -> ClientError {
    ClientError::Kernel(format!("Could not save file: {err}"))
}

fn network_error(_: reqwest::Error) -> ClientError {
    ClientError::Network("Download interrupted. Try again to get a new link.".into())
}

async fn stream(
    mut response: reqwest::Response,
    size: u64,
    file: &mut tokio::fs::File,
) -> Result<(), ClientError> {
    if response.status() != reqwest::StatusCode::OK
        || response
            .content_length()
            .is_some_and(|length| length != size)
    {
        return Err(invalid());
    }
    let mut remaining = size;
    while let Some(chunk) = response.chunk().await.map_err(network_error)? {
        remaining = remaining
            .checked_sub(chunk.len() as u64)
            .ok_or_else(invalid)?;
        file.write_all(&chunk).await.map_err(io_error)?;
    }
    if remaining != 0 {
        return Err(invalid());
    }
    Ok(())
}

async fn write(file: &mut tokio::fs::File, download: FileDownload) -> Result<(), ClientError> {
    let size = download.file.size_bytes;
    match download.content {
        DownloadContent::BytesBase64(encoded) => {
            if size > MAX_INLINE_OUTPUT_BYTES || encoded.len() != 4 * (size as usize).div_ceil(3) {
                return Err(invalid());
            }
            let bytes = STANDARD.decode(encoded).map_err(|_| invalid())?;
            if bytes.len() as u64 != size {
                return Err(invalid());
            }
            file.write_all(&bytes).await.map_err(io_error)?;
        }
        DownloadContent::DownloadUrl(url) => {
            let client = reqwest::Client::builder()
                .https_only(true)
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(std::time::Duration::from_secs(30))
                .read_timeout(std::time::Duration::from_secs(60))
                .build()
                .map_err(network_error)?;
            let response = client.get(url).send().await.map_err(network_error)?;
            stream(response, size, file).await?;
        }
    }
    file.flush().await.map_err(io_error)
}

async fn save(path: &Path, download: FileDownload) -> Result<(), ClientError> {
    let mut options = tokio::fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(path).await.map_err(io_error)?;
    let result = write(&mut file, download).await;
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
        let download: FileDownload = serde_json::from_value(download)?;
        if Some(download.file.name.as_str()) != suggested_download_name(req)
            || req.payload["id"] != download.file.id
            || download.file.size_bytes > MAX_OUTPUT_FILE_BYTES
        {
            return Err(invalid());
        }
        save(path, download).await
    }
}
