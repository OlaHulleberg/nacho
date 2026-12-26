use nacho_contracts::ui::{
    UiActionReq, UiActionRes, UiClientContext, UiSnapshot, UiUpdateRes, UiViewport,
};
use nacho_gpui::{RefreshError, UiBackend, UiFuture};
use nacho_mobile_client::{Client, Error};
use std::{ffi::c_void, sync::LazyLock};
use tokio::sync::watch;

pub(super) static ACTIVE: LazyLock<watch::Sender<bool>> = LazyLock::new(|| watch::channel(false).0);

#[unsafe(export_name = "Java_app_getnacho_android_NachoActivity_windowActive")]
extern "system" fn window_active(_: *mut c_void, _: *mut c_void, active: u8) {
    ACTIVE.send_replace(active != 0);
}

pub(super) struct DeviceBackend {
    pub client: Client,
    pub revocation: crate::device::Revocation,
}

impl UiBackend for DeviceBackend {
    fn client_context(&self, viewport: UiViewport) -> UiClientContext {
        crate::platform::client_context(viewport)
    }

    fn get_ui_snapshot(&self, client: UiClientContext) -> UiFuture<'_, UiSnapshot> {
        Box::pin(async move {
            self.client
                .get_ui_snapshot(&client)
                .await
                .map_err(|e| self.revocation.report(e))
        })
    }

    fn get_ui_update(
        &self,
        since: Option<u64>,
        client: UiClientContext,
    ) -> UiFuture<'_, UiUpdateRes> {
        Box::pin(async move {
            self.client
                .get_ui_update(since, &client)
                .await
                .map_err(|e| self.revocation.report(e))
        })
    }

    fn poll_ui(
        &self,
        since: Option<u64>,
        client: UiClientContext,
    ) -> UiFuture<'_, UiUpdateRes, RefreshError> {
        Box::pin(async move {
            let result = if since.is_some() {
                self.client.get_ui_update(since, &client).await
            } else {
                self.client
                    .get_ui_snapshot(&client)
                    .await
                    .map(|snapshot| UiUpdateRes::Snapshot {
                        snapshot: Box::new(snapshot),
                    })
            };
            result.map_err(|error| {
                let retry_after = match error {
                    Error::RetryAfter(delay) => Some(delay),
                    _ if error.is_transient() => Some(std::time::Duration::ZERO),
                    _ => None,
                };
                RefreshError {
                    message: self.revocation.report(error),
                    retry_after,
                }
            })
        })
    }

    fn dispatch_ui_action(
        &self,
        req: UiActionReq,
        client: UiClientContext,
    ) -> UiFuture<'_, UiActionRes> {
        Box::pin(async move {
            self.client
                .dispatch_ui_action(&req, &client)
                .await
                .map_err(|e| self.revocation.report(e))
        })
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
