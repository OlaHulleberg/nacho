use super::{Context, NachoApp, UiActionReq, UiClient, run_on_tokio};
use crate::SavedFile;
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) fn expired(req: &UiActionReq) -> bool {
    req.payload["expires_at_ms"]
        .as_u64()
        .is_some_and(|deadline| {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default();
            now.as_millis() >= u128::from(deadline)
        })
}

impl NachoApp {
    pub(crate) fn download_client(&self) -> Option<UiClient> {
        self.injected_backend()?;
        self.backend().filter(UiClient::supports_downloads)
    }

    pub(super) fn start_backend_download(
        &mut self,
        client: UiClient,
        req: UiActionReq,
        cx: &mut Context<Self>,
    ) {
        if expired(&req) {
            self.push_toast("This file has expired.", true, cx);
            return;
        }
        let open = req.action_id == "open_download";
        self.mark_action_pending(&req.surface_id, cx);
        self.run_file_save(
            Some(req.surface_id.clone()),
            async move { client.save_download(req, open).await },
            cx,
        );
    }

    pub(crate) fn run_file_save(
        &self,
        surface: Option<String>,
        save: impl Future<Output = Result<SavedFile, String>> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let result = run_on_tokio(&runtime, save).await;
            let _ = this.update(cx, |app, cx| {
                if let Some(id) = surface {
                    app.clear_action_pending(&id);
                }
                match result {
                    Ok(saved) => app.push_toast(saved.message, false, cx),
                    Err(err) => app.push_toast(err, true, cx),
                }
            });
        })
        .detach();
    }
}
