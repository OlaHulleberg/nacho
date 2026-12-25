use super::index::Index;
use nacho_contracts::ui::{TextSize, UiNode, UiSurface, UiTone};
use nacho_kernel::{Kernel, KernelError, Payload};
use serde_json::json;

pub(super) const PLUGIN: &str = "nacho.cf.device-ui";
pub(super) const SERVICE: &str = "service.ui.device_status";
const STATUS: &str = "nacho.cf.device-ui.status";

pub(crate) async fn register_status(kernel: &Kernel) -> Result<(), KernelError> {
    let registration = json!({
        "id":STATUS,"plugin_id":PLUGIN,"service":SERVICE,"slot":"status_bar",
        "scoped_invalidation":true
    });
    kernel
        .call_service(
            "service.ui.shell",
            "register_slot_provider",
            Payload::json(&registration)?,
        )
        .await?;
    Ok(())
}

impl Index {
    pub fn status(&self) -> Option<UiSurface> {
        let mut messages = Vec::new();
        if self.invalid_threads > 0 {
            messages.push("Some threads have invalid details and can’t be shown.");
        }
        if self.decisions_incomplete {
            messages.push("Some pending requests are unavailable. Retrying…");
        }
        if self.live_unavailable.is_some() {
            messages.push("Live updates are unavailable. Retrying…");
        }
        (!messages.is_empty()).then(|| UiSurface {
            id: STATUS.into(),
            plugin_id: PLUGIN.into(),
            service: SERVICE.into(),
            priority: 0,
            root: UiNode::RichText {
                value: messages.join(" "),
                size: TextSize::Sm,
                tone: UiTone::Warning,
                bold: false,
                mono: false,
                truncate: false,
                color: None,
                size_px: None,
                weight: None,
            },
        })
    }
}
