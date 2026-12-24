use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{Context, Image};
use nacho_contracts::ui::{UiActionReq, UiClientContext};
use nacho_host_local::client::{can_open_with_system, is_image_download, suggested_download_name};

use super::{NachoApp, run_on_tokio};
use crate::UiBackend;
use crate::client::ClientError;
use crate::media::{LightboxEntry, image_format_from_mime};
use crate::remote_image::{RemoteImageState, detect_image_format};
use crate::transport::UiTransport;

fn cache_key(req: &UiActionReq) -> String {
    format!(
        "download:{:?}",
        (&req.service, &req.plugin_id, &req.payload)
    )
}

fn expired(req: &UiActionReq) -> bool {
    req.payload["expires_at_ms"]
        .as_u64()
        .is_some_and(|deadline| {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default();
            now.as_millis() >= u128::from(deadline)
        })
}

fn preview_image(mime: &str, bytes: Vec<u8>) -> Option<Arc<Image>> {
    let format = image_format_from_mime(mime)?;
    if detect_image_format(None, &bytes)? != format {
        return None;
    }
    let reader = image::ImageReader::new(std::io::Cursor::new(&bytes))
        .with_guessed_format()
        .ok()?;
    let (width, height) = reader.into_dimensions().ok()?;
    if !(1..=32_000_000).contains(&width.saturating_mul(height)) {
        return None;
    }
    Some(Arc::new(Image::from_bytes(format, bytes)))
}

async fn load_image(
    transport: &UiTransport,
    req: &UiActionReq,
    client: &UiClientContext,
) -> Result<Option<Arc<Image>>, ClientError> {
    let bytes = transport.download_image_with_context(req, client).await?;
    let mime = req.payload["mime_type"].as_str().unwrap_or_default();
    Ok(preview_image(mime, bytes))
}

enum OpenResult {
    Preview(Arc<Image>),
    Saved(PathBuf),
}

async fn open(
    transport: &UiTransport,
    req: &UiActionReq,
    client: &UiClientContext,
) -> Result<OpenResult, ClientError> {
    if is_image_download(req)
        && let Some(image) = load_image(transport, req, client).await?
    {
        return Ok(OpenResult::Preview(image));
    }
    transport
        .save_in_downloads_with_context(req, client)
        .await
        .map(OpenResult::Saved)
}

impl NachoApp {
    pub(super) fn download_file(&mut self, req: UiActionReq, cx: &mut Context<Self>) {
        let Some(name) = nacho_host_local::client::suggested_download_name(&req) else {
            self.push_toast("Invalid download name", true, cx);
            return;
        };
        let Some(transport) = self.transport() else {
            self.push_toast("Not connected", true, cx);
            return;
        };
        let home = std::env::home_dir().unwrap_or_default();
        let downloads = home.join("Downloads");
        let directory = if downloads.is_dir() { downloads } else { home };
        let picker = cx.prompt_for_new_path(&directory, Some(name));
        let client = transport.client_context(*self.refresh.viewport.borrow());
        let runtime = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let path = match picker.await {
                Ok(Ok(Some(path))) => path,
                Ok(Ok(None)) => return,
                _ => {
                    let _ = this.update(cx, |app, cx| {
                        app.push_toast("Couldn't open Save As", true, cx)
                    });
                    return;
                }
            };
            let key = req.surface_id.clone();
            let _ = this.update(cx, |app, cx| app.mark_action_pending(&key, cx));
            let result = run_on_tokio(&runtime, async move {
                transport
                    .save_download_with_context(&req, &path, &client)
                    .await
                    .map_err(|e| e.to_string())
            })
            .await;
            let _ = this.update(cx, |app, cx| {
                app.pending_actions.remove(&key);
                app.pending_since.remove(&key);
                app.live_pending_actions.remove(&key);
                match result {
                    Ok(()) => app.push_toast("File saved", false, cx),
                    Err(err) => app.push_toast(err, true, cx),
                }
            });
        })
        .detach();
    }

    pub(crate) fn retry_preview(&mut self, req: &UiActionReq, cx: &mut Context<Self>) {
        self.remote_images.clear_failure(&cache_key(req));
        cx.notify();
    }

    pub(crate) fn download_preview(
        &mut self,
        req: UiActionReq,
        cx: &mut Context<Self>,
    ) -> RemoteImageState {
        if !is_image_download(&req) || expired(&req) {
            return RemoteImageState::Failed;
        }
        let key = cache_key(&req);
        if let Some(state) = self.remote_images.lookup(&key) {
            return state;
        }
        if self.remote_images.previews_busy() {
            return RemoteImageState::Loading;
        }
        let Some(transport) = self.transport() else {
            return RemoteImageState::Failed;
        };
        self.remote_images.mark_loading(&key);
        let client = transport.client_context(*self.refresh.viewport.borrow());
        let runtime = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let image = run_on_tokio(&runtime, async move {
                load_image(&transport, &req, &client)
                    .await
                    .map_err(|e| e.to_string())
            })
            .await
            .ok()
            .flatten();
            let _ = this.update(cx, |app, cx| {
                app.remote_images.store_result(&key, image);
                cx.notify();
            });
        })
        .detach();
        RemoteImageState::Loading
    }

    pub(super) fn open_download(&mut self, req: UiActionReq, cx: &mut Context<Self>) {
        let Some(name) = suggested_download_name(&req).map(str::to_owned) else {
            self.push_toast("Invalid download name", true, cx);
            return;
        };
        if expired(&req) {
            self.push_toast("This file has expired.", true, cx);
            return;
        }
        let Some(transport) = self.transport() else {
            self.push_toast("Not connected", true, cx);
            return;
        };
        let key = cache_key(&req);
        if let Some(RemoteImageState::Ready(image)) = self.remote_images.lookup(&key) {
            self.show_download(name, image, cx);
            return;
        }
        let id = req.surface_id.clone();
        self.mark_action_pending(&id, cx);
        let client = transport.client_context(*self.refresh.viewport.borrow());
        let runtime = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let result = run_on_tokio(&runtime, async move {
                open(&transport, &req, &client)
                    .await
                    .map_err(|e| e.to_string())
            })
            .await;
            let _ = this.update(cx, |app, cx| {
                app.pending_actions.remove(&id);
                app.pending_since.remove(&id);
                app.live_pending_actions.remove(&id);
                match result {
                    Ok(OpenResult::Preview(image)) => {
                        app.remote_images.store_result(&key, Some(image.clone()));
                        app.show_download(name, image, cx);
                    }
                    Ok(OpenResult::Saved(path)) => {
                        if can_open_with_system(&path) {
                            cx.open_with_system(&path);
                        } else {
                            cx.reveal_path(&path);
                        }
                        app.push_toast(format!("Saved {}", path.display()), false, cx);
                    }
                    Err(err) => app.push_toast(err, true, cx),
                }
            });
        })
        .detach();
    }

    fn show_download(&mut self, name: String, image: Arc<Image>, cx: &mut Context<Self>) {
        let size_bytes = image.bytes().len() as u64;
        self.open_lightbox(
            vec![LightboxEntry {
                name,
                size_bytes,
                image,
            }],
            0,
            cx,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_preserves_original_and_rejects_mislabeled_or_malformed_images() {
        let bytes = include_bytes!("../../../../../assets/nacho-logo.png");
        let preview = preview_image("image/png", bytes.to_vec());
        assert!(preview.is_some_and(|image| image.bytes() == bytes.as_slice()));
        assert!(preview_image("image/jpeg", bytes.to_vec()).is_none());
        assert!(preview_image("image/png", bytes[..12].to_vec()).is_none());
        assert!(preview_image("image/png", b"<svg/>".to_vec()).is_none());
    }
}
