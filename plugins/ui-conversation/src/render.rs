use nacho_contracts::ui::{UiClientContext, UiNode, UiSurface};
use serde_json::Value;

use crate::api::PRIORITY;
use crate::cache::CachedChatFrame;
use crate::host::{Host, HostError, decode, encode};
use crate::manifest::{ID, SERVICE};
use crate::state;
use crate::{chat, plugins_page, settings_page};

pub(crate) const SURFACE_ID: &str = "nacho.ui.conversation.center-stage";

pub(crate) fn client_context(input: &Value) -> Result<Option<UiClientContext>, HostError> {
    decode(input["client_context"].clone())
}

pub(crate) async fn render<H: Host>(host: &H, input: &Value) -> Result<Value, HostError> {
    encode(&surface(host, client_context(input)?.as_ref()).await?)
}

pub(crate) async fn surface<H: Host>(
    host: &H,
    client_context: Option<&UiClientContext>,
) -> Result<UiSurface, HostError> {
    Ok(surface_with_frame(host, client_context).await?.0)
}

pub(crate) async fn surface_with_frame<H: Host>(
    host: &H,
    client_context: Option<&UiClientContext>,
) -> Result<(UiSurface, Option<CachedChatFrame>), HostError> {
    let studio = state::load(host).await?;
    let (root, frame): (UiNode, Option<CachedChatFrame>) = match studio.active_view.as_str() {
        "plugins" => (plugins_page::page(host, &studio).await, None),
        "settings" => (
            settings_page::page(host, &studio, client_context).await,
            None,
        ),
        _ => {
            let (node, cached) = chat::stage_with_frame(host, client_context).await?;
            (node, Some(cached))
        }
    };
    if frame.is_none() {
        chat::clock::stop(host).await;
    }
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