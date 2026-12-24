use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;

use nacho_contracts::ui::{
    UiActionReq, UiActionRes, UiClientContext, UiFormFactor, UiInput, UiSnapshot, UiUpdateRes,
    UiViewport,
};
use tokio::sync::watch;

pub type UiFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, String>> + Send + 'a>>;

pub trait UiBackend: Send + Sync + 'static {
    fn get_ui_snapshot(&self, client: UiClientContext) -> UiFuture<'_, UiSnapshot>;
    fn get_ui_update(
        &self,
        since: Option<u64>,
        client: UiClientContext,
    ) -> UiFuture<'_, UiUpdateRes>;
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

    fn context(&self) -> UiClientContext {
        let viewport = *self.viewport.borrow();
        self.backend.client_context(viewport)
    }

    pub(crate) fn get_ui_snapshot(&self) -> UiFuture<'_, UiSnapshot> {
        self.backend.get_ui_snapshot(self.context())
    }

    pub(crate) async fn get_ui_update(&self, since: Option<u64>) -> Result<UiUpdateRes, String> {
        let context = self.context();
        let resized = self
            .viewport
            .has_changed()
            .map_err(|_| "UI unmounted".to_owned())?;
        if since.is_some() && !resized {
            return self.backend.get_ui_update(since, context).await;
        }
        Ok(UiUpdateRes::Snapshot {
            snapshot: Box::new(self.backend.get_ui_snapshot(context).await?),
        })
    }

    pub(crate) fn dispatch_ui_action(&self, req: UiActionReq) -> UiFuture<'_, UiActionRes> {
        self.backend.dispatch_ui_action(req, self.context())
    }
}
