use std::path::{Path, PathBuf};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use nacho_contracts::file_store::{
    DownloadContent, FileDownload, INLINE_IMAGE_MIMES, MAX_INLINE_IMAGE_BYTES,
    MAX_INLINE_OUTPUT_BYTES, MAX_OUTPUT_FILE_BYTES,
};
use nacho_contracts::ui::{UiActionReq, UiClientContext};
use tokio::io::{AsyncWrite, AsyncWriteExt};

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

pub fn is_image_download(req: &UiActionReq) -> bool {
    req.payload["mime_type"]
        .as_str()
        .is_some_and(|mime| INLINE_IMAGE_MIMES.contains(&mime.to_ascii_lowercase().as_str()))
        && matches!(
            req.payload["size_bytes"].as_u64(),
            Some(1..=MAX_INLINE_IMAGE_BYTES)
        )
}

pub fn can_open_with_system(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|ext| ext.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "pdf"
            | "txt"
            | "md"
            | "csv"
            | "json"
            | "zip"
            | "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "webp"
            | "bmp"
            | "tiff"
            | "avif"
            | "heic"
            | "mp3"
            | "wav"
            | "mp4"
            | "mov"
            | "webm"
            | "docx"
            | "xlsx"
            | "pptx"
            | "odt"
            | "ods"
            | "odp"
    )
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
    file: &mut (impl AsyncWrite + Unpin),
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

async fn write(
    file: &mut (impl AsyncWrite + Unpin),
    download: FileDownload,
) -> Result<(), ClientError> {
    let size = download.file.size_bytes;
    match download.content {
        DownloadContent::BytesBase64(encoded) => {
            let limit = if INLINE_IMAGE_MIMES
                .contains(&download.file.mime_type.to_ascii_lowercase().as_str())
            {
                MAX_INLINE_IMAGE_BYTES
            } else {
                MAX_INLINE_OUTPUT_BYTES
            };
            if size > limit || encoded.len() != 4 * (size as usize).div_ceil(3) {
                return Err(invalid());
            }
            let bytes = STANDARD.decode(encoded).map_err(|_| invalid())?;
            if bytes.len() as u64 != size {
                return Err(invalid());
            }
            file.write_all(&bytes).await.map_err(io_error)?;
        }
        DownloadContent::DownloadUrl(url) => {
            let url = reqwest::Url::parse(&url).map_err(|_| invalid())?;
            if !url.username().is_empty() || url.password().is_some() {
                return Err(invalid());
            }
            let client = crate::capabilities::http_local::tls::http()
                .map_err(ClientError::Network)?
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

async fn create(path: &Path) -> std::io::Result<tokio::fs::File> {
    let mut options = tokio::fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    options.mode(0o600);
    options.open(path).await
}

async fn save(
    path: &Path,
    mut file: tokio::fs::File,
    download: FileDownload,
) -> Result<(), ClientError> {
    let result = write(&mut file, download).await;
    if result.is_err() {
        drop(file);
        let _ = tokio::fs::remove_file(path).await;
    }
    result
}

async fn save_unique(dir: &Path, download: FileDownload) -> Result<PathBuf, ClientError> {
    let name = &download.file.name;
    let (stem, suffix) = name.split_at(name.rfind('.').unwrap_or(name.len()));
    let mut path = dir.join(name);
    for index in 1..=1000 {
        match create(&path).await {
            Ok(file) => {
                save(&path, file, download).await?;
                return Ok(path);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                path = dir.join(format!("{stem} ({index}){suffix}"));
            }
            Err(err) => return Err(io_error(err)),
        }
    }
    Err(ClientError::Kernel(
        "Choose a different download name.".into(),
    ))
}

impl UiTransport {
    async fn request_download(
        &self,
        req: &UiActionReq,
        context: Option<&UiClientContext>,
    ) -> Result<FileDownload, ClientError> {
        let mut res = self.action(req, context).await?;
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
            || req
                .payload
                .get("size_bytes")
                .is_some_and(|v| *v != download.file.size_bytes)
            || req
                .payload
                .get("mime_type")
                .is_some_and(|v| *v != download.file.mime_type)
        {
            return Err(invalid());
        }
        Ok(download)
    }

    pub async fn save_download_with_opener<W, O, F, Fut>(
        &self,
        req: &UiActionReq,
        client: &UiClientContext,
        open_writer: O,
    ) -> Result<(nacho_contracts::file_store::AttachmentRef, W, F), ClientError>
    where
        W: AsyncWrite + Unpin,
        O: FnOnce(&nacho_contracts::file_store::AttachmentRef) -> Fut,
        Fut: Future<Output = Result<(W, F), ClientError>>,
    {
        let download = self.request_download(req, Some(client)).await?;
        let file = download.file.clone();
        let (writer, handle) = open_writer(&file).await?;
        let mut writer = writer;
        write(&mut writer, download).await?;
        Ok((file, writer, handle))
    }

    pub async fn download_image(&self, req: &UiActionReq) -> Result<Vec<u8>, ClientError> {
        self.image(req, None).await
    }

    pub async fn download_image_with_context(
        &self,
        req: &UiActionReq,
        client: &UiClientContext,
    ) -> Result<Vec<u8>, ClientError> {
        self.image(req, Some(client)).await
    }

    async fn image(
        &self,
        req: &UiActionReq,
        context: Option<&UiClientContext>,
    ) -> Result<Vec<u8>, ClientError> {
        if !is_image_download(req) {
            return Err(invalid());
        }
        let download = self.request_download(req, context).await?;
        let mut bytes = Vec::with_capacity(download.file.size_bytes as usize);
        write(&mut bytes, download).await?;
        Ok(bytes)
    }

    pub async fn save_download(&self, req: &UiActionReq, path: &Path) -> Result<(), ClientError> {
        self.save_to_path(req, path, None).await
    }

    pub async fn save_download_with_context(
        &self,
        req: &UiActionReq,
        path: &Path,
        client: &UiClientContext,
    ) -> Result<(), ClientError> {
        self.save_to_path(req, path, Some(client)).await
    }

    async fn save_to_path(
        &self,
        req: &UiActionReq,
        path: &Path,
        context: Option<&UiClientContext>,
    ) -> Result<(), ClientError> {
        let download = self.request_download(req, context).await?;
        save(path, create(path).await.map_err(io_error)?, download).await
    }

    pub async fn save_in_downloads(&self, req: &UiActionReq) -> Result<PathBuf, ClientError> {
        self.save_to_downloads(req, None).await
    }

    pub async fn save_in_downloads_with_context(
        &self,
        req: &UiActionReq,
        client: &UiClientContext,
    ) -> Result<PathBuf, ClientError> {
        self.save_to_downloads(req, Some(client)).await
    }

    async fn save_to_downloads(
        &self,
        req: &UiActionReq,
        context: Option<&UiClientContext>,
    ) -> Result<PathBuf, ClientError> {
        let dir = std::env::home_dir()
            .ok_or_else(|| ClientError::Kernel("No downloads directory".into()))?
            .join("Downloads");
        let download = self.request_download(req, context).await?;
        tokio::fs::create_dir_all(&dir).await.map_err(io_error)?;
        save_unique(&dir, download).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nacho_contracts::file_store::AttachmentRef;

    #[tokio::test]
    async fn only_images_can_exceed_inline_output_limit() {
        let size = MAX_INLINE_OUTPUT_BYTES + 1;
        let mut download = FileDownload {
            file: AttachmentRef {
                id: "file".into(),
                name: "image.png".into(),
                size_bytes: size,
                mime_type: "image/png".into(),
            },
            content: DownloadContent::BytesBase64(STANDARD.encode(vec![0; size as usize])),
        };
        let mut bytes = Vec::new();
        assert!(write(&mut bytes, download.clone()).await.is_ok());
        assert_eq!(bytes.len() as u64, size);
        download.file.mime_type = "text/plain".into();
        assert!(write(&mut bytes, download).await.is_err());
    }
}

#[cfg(test)]
mod opener_tests {
    use super::*;
    use nacho_kernel::{
        BoxFuture, Context, Kernel, KernelError, Manifest, Payload, PluginInstance,
    };
    use serde_json::json;
    use std::sync::Arc;

    struct Source;

    impl PluginInstance for Source {
        fn describe(&self) -> Manifest {
            Manifest {
                id: "source".into(),
                version: "1.0.0".into(),
                provides: vec!["files".into()],
                requires: vec![],
            }
        }

        fn mount<'a>(&'a self, ctx: Context, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
            Box::pin(async move {
                ctx.provide_service("files")?;
                Ok(())
            })
        }

        fn invoke_service<'a>(
            &'a self,
            _: &'a str,
            _: &'a str,
            input: Payload,
        ) -> BoxFuture<'a, Result<Payload, KernelError>> {
            Box::pin(async move {
                let req: UiActionReq = input.parse_json()?;
                let encoded = if req.action_id == "short" {
                    "YQ=="
                } else {
                    "YWJj"
                };
                Payload::json(&json!({"ok":true, "data":{"download":{
                    "file":{"id":"a","name":"a.txt","size_bytes":3,"mime_type":"text/plain"},
                    "bytes_base64":encoded
                }}}))
            })
        }
    }

    #[tokio::test]
    async fn validates_before_open_and_checks_exact_size() {
        let kernel = Kernel::new();
        kernel
            .register_plugin(Arc::new(Source), Payload::empty())
            .await
            .unwrap();
        let transport = UiTransport::InProcess { kernel };
        let client = UiClientContext::default();
        let mut req = UiActionReq {
            surface_id: "item".into(),
            plugin_id: "source".into(),
            service: "files".into(),
            action_id: "download_file".into(),
            payload: json!({"id":"wrong","name":"a.txt"}),
        };
        let mut opened = false;
        let result = transport
            .save_download_with_opener(&req, &client, |_| {
                opened = true;
                async { Ok((Vec::new(), ())) }
            })
            .await;
        assert!(result.is_err());
        assert!(!opened);
        req.payload["id"] = json!("a");
        let open = |file: &nacho_contracts::file_store::AttachmentRef| {
            let metadata = file.clone();
            async move { Ok((Vec::new(), metadata)) }
        };
        let (file, bytes, metadata) = transport
            .save_download_with_opener(&req, &client, open)
            .await
            .unwrap();
        assert_eq!(metadata, file);
        assert_eq!(bytes, b"abc");
        req.action_id = "short".into();
        assert!(
            transport
                .save_download_with_opener(&req, &client, open)
                .await
                .is_err()
        );
    }
}
