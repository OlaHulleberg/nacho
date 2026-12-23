use nacho_contracts::ui::{
    UiActionReq, UiActionRes, UiClientContext, UiSnapshot, UiUpdateRes, UiViewport,
};
use nacho_gpui::{UiBackend, UiFuture};
use nacho_mobile_client::Client;

pub(super) struct DeviceBackend(pub Client);

impl UiBackend for DeviceBackend {
    fn client_context(&self, viewport: UiViewport) -> UiClientContext {
        crate::platform::client_context(viewport)
    }

    fn get_ui_snapshot(&self, client: UiClientContext) -> UiFuture<'_, UiSnapshot> {
        Box::pin(async move {
            self.0
                .get_ui_snapshot(&client)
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
            self.0
                .get_ui_update(since, &client)
                .await
                .map_err(|e| e.to_string())
        })
    }

    fn dispatch_ui_action(
        &self,
        req: UiActionReq,
        client: UiClientContext,
    ) -> UiFuture<'_, UiActionRes> {
        Box::pin(async move {
            self.0
                .dispatch_ui_action(&req, &client)
                .await
                .map_err(|e| e.to_string())
        })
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
