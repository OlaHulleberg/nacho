use nacho_contracts::ui::{
    UiActionReq, UiActionRes, UiClientContext, UiSnapshot, UiUpdateRes, UiViewport,
};
use nacho_gpui::{SavedFile, UiBackend, UiFuture, UiTransport};

use std::{ffi::c_void, sync::LazyLock};
use tokio::sync::watch;

pub(super) static ACTIVE: LazyLock<watch::Sender<bool>> = LazyLock::new(|| watch::channel(false).0);

#[unsafe(export_name = "Java_app_getnacho_android_NachoActivity_windowActive")]
extern "system" fn window_active(_: *mut c_void, _: *mut c_void, active: u8) {
    ACTIVE.send_replace(active != 0);
}

pub(super) struct HostBackend {
    pub gate: std::sync::Arc<nacho_host_local::BootGate>,
    pub transport: UiTransport,
    pub updates: watch::Receiver<u64>,
}

impl UiBackend for HostBackend {
    fn supports_downloads(&self) -> bool {
        true
    }

    fn save_download(
        &self,
        req: UiActionReq,
        client: UiClientContext,
        open: bool,
    ) -> UiFuture<'_, SavedFile> {
        Box::pin(super::downloads::save_download(
            &self.transport,
            req,
            client,
            open,
        ))
    }

    fn save_image_bytes(
        &self,
        filename: String,
        mime_type: String,
        bytes: Vec<u8>,
    ) -> UiFuture<'_, SavedFile> {
        Box::pin(super::downloads::save_image_bytes(
            filename, mime_type, bytes,
        ))
    }

    fn first_frame_rendered(&self) {
        self.gate.open();
    }
    fn client_context(&self, viewport: UiViewport) -> UiClientContext {
        crate::platform::client_context(viewport)
    }

    fn get_ui_snapshot(&self, client: UiClientContext) -> UiFuture<'_, UiSnapshot> {
        UiBackend::get_ui_snapshot(&self.transport, client)
    }

    fn get_ui_update(
        &self,
        since: Option<u64>,
        client: UiClientContext,
    ) -> UiFuture<'_, UiUpdateRes> {
        UiBackend::get_ui_update(&self.transport, since, client)
    }

    fn dispatch_ui_action(
        &self,
        req: UiActionReq,
        client: UiClientContext,
    ) -> UiFuture<'_, UiActionRes> {
        UiBackend::dispatch_ui_action(&self.transport, req, client)
    }

    fn updates(&self) -> Option<watch::Receiver<u64>> {
        Some(self.updates.clone())
    }

    fn window_activity(&self) -> Option<watch::Receiver<bool>> {
        Some(ACTIVE.subscribe())
    }

    fn keyboard(&self, visible: bool) {
        if visible {
            gpui_mobile::show_keyboard();
        } else {
            gpui_mobile::hide_keyboard();
        }
    }

    fn release_import(&self, path: &std::path::Path) {
        crate::qr::release_import(path);
    }
}
