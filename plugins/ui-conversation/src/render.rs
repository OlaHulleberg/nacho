use nacho_contracts::ui::{UiNode, UiSurface};
use serde_json::Value;

use crate::api::PRIORITY;
use crate::cache::CachedChatFrame;
use crate::host::{Host, HostError, encode};
use crate::manifest::{ID, SERVICE};
use crate::state;
use crate::{chat, plugins_page, settings_page};

pub(crate) const SURFACE_ID: &str = "nacho.ui.conversation.center-stage";

pub(crate) async fn render<H: Host>(host: &H) -> Result<Value, HostError> {
    encode(&surface(host).await?)
}

pub(crate) async fn surface<H: Host>(host: &H) -> Result<UiSurface, HostError> {
    Ok(surface_with_frame(host).await?.0)
}

pub(crate) async fn surface_with_frame<H: Host>(
    host: &H,
) -> Result<(UiSurface, Option<CachedChatFrame>), HostError> {
    let studio = state::load(host).await?;
    let (root, frame): (UiNode, Option<CachedChatFrame>) = match studio.active_view.as_str() {
        "plugins" => (plugins_page::page(host, &studio).await, None),
        "settings" => (settings_page::page(host, &studio).await, None),
        _ => {
            let (node, cached) = chat::stage_with_frame(host).await?;
            (node, Some(cached))
        }
    };
    Ok((wrap_surface(root), frame))
}

pub(crate) fn wrap_surface(root: UiNode) -> UiSurface {
    UiSurface {
        id: SURFACE_ID.to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        priority: PRIORITY,
        root,
    }
}