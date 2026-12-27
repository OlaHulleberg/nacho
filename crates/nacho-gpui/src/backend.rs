use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use nacho_contracts::ui::{
    UiActionReq, UiActionRes, UiClientContext, UiFormFactor, UiInput, UiSnapshot, UiUpdateRes,
    UiViewport,
};
use tokio::sync::watch;

pub type UiFuture<'a, T, E = String> = Pin<Box<dyn Future<Output = Result<T, E>> + Send + 'a>>;

#[derive(Debug)]
pub struct RefreshError {
    pub message: String,
    pub retry_after: Option<Duration>,
}

impl From<String> for RefreshError {
    fn from(message: String) -> Self {
        Self {
            message,
            retry_after: Some(Duration::ZERO),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedFile {
    pub message: String,
}

pub trait UiBackend: Send + Sync + 'static {
    fn supports_downloads(&self) -> bool {
        false
    }

    fn save_download(
        &self,
        _req: UiActionReq,
        _client: UiClientContext,
        _open: bool,
    ) -> UiFuture<'_, SavedFile> {
        Box::pin(async { Err("File downloads are unavailable on this device.".to_owned()) })
    }

    fn save_image_bytes(
        &self,
        _filename: String,
        _mime_type: String,
        _bytes: Vec<u8>,
    ) -> UiFuture<'_, SavedFile> {
        Box::pin(async { Err("File downloads are unavailable on this device.".to_owned()) })
    }

    fn first_frame_rendered(&self) {}
    fn get_ui_snapshot(&self, client: UiClientContext) -> UiFuture<'_, UiSnapshot>;
    fn get_ui_update(
        &self,
        since: Option<u64>,
        client: UiClientContext,
    ) -> UiFuture<'_, UiUpdateRes>;
    fn poll_ui(
        &self,
        since: Option<u64>,
        client: UiClientContext,
    ) -> UiFuture<'_, UiUpdateRes, RefreshError> {
        Box::pin(async move {
            if since.is_some() {
                return self.get_ui_update(since, client).await.map_err(Into::into);
            }
            Ok(UiUpdateRes::Snapshot {
                snapshot: Box::new(self.get_ui_snapshot(client).await?),
            })
        })
    }

    fn dispatch_ui_action(
        &self,
        req: UiActionReq,
        client: UiClientContext,
    ) -> UiFuture<'_, UiActionRes>;

    fn client_context(&self, viewport: UiViewport) -> UiClientContext {
        UiClientContext {
            os: std::env::consts::OS.to_owned(),
            form_factor: UiFormFactor::Desktop,
            input: UiInput::Pointer,
            viewport,
        }
    }

    fn updates(&self) -> Option<watch::Receiver<u64>> {
        None
    }

    fn window_activity(&self) -> Option<watch::Receiver<bool>> {
        None
    }

    fn keyboard(&self, _visible: bool) {}

    fn release_import(&self, _path: &Path) {}
}

#[derive(Clone)]
pub(crate) struct UiClient {
    backend: Arc<dyn UiBackend>,
    viewport: watch::Receiver<UiViewport>,
}

impl UiClient {
    pub(crate) fn new(backend: Arc<dyn UiBackend>, viewport: watch::Receiver<UiViewport>) -> Self {
        Self { backend, viewport }
    }

    pub(crate) fn supports_downloads(&self) -> bool {
        self.backend.supports_downloads()
    }

    pub(crate) fn save_download(&self, req: UiActionReq, open: bool) -> UiFuture<'_, SavedFile> {
        self.backend.save_download(req, self.context(), open)
    }

    pub(crate) fn save_image_bytes(
        &self,
        filename: String,
        mime_type: String,
        bytes: Vec<u8>,
    ) -> UiFuture<'_, SavedFile> {
        self.backend.save_image_bytes(filename, mime_type, bytes)
    }

    fn context(&self) -> UiClientContext {
        let viewport = *self.viewport.borrow();
        self.backend.client_context(viewport)
    }

    pub(crate) fn get_ui_snapshot(&self) -> UiFuture<'_, UiSnapshot> {
        self.backend.get_ui_snapshot(self.context())
    }

    pub(crate) async fn get_ui_update(&self, since: Option<u64>) -> Result<UiUpdateRes, String> {
        self.poll_ui(since).await.map_err(|err| err.message)
    }

    pub(crate) async fn poll_ui(&self, since: Option<u64>) -> Result<UiUpdateRes, RefreshError> {
        let context = self.context();
        let resized = self
            .viewport
            .has_changed()
            .map_err(|_| "UI unmounted".to_owned())?;
        self.backend
            .poll_ui(since.filter(|_| !resized), context)
            .await
    }

    pub(crate) fn dispatch_ui_action(&self, req: UiActionReq) -> UiFuture<'_, UiActionRes> {
        self.backend.dispatch_ui_action(req, self.context())
    }
}
