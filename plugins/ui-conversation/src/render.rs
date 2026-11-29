use nacho_contracts::ui::{UiNode, UiSlot, UiSurface};
use serde_json::Value;

use crate::api::PRIORITY;
use crate::host::{Host, HostError, encode};
use crate::manifest::{ID, SERVICE};
use crate::state;
use crate::{chat, plugins_page, settings_page};

pub(crate) const SURFACE_ID: &str = "nacho.ui.conversation.center-stage";

pub(crate) async fn render<H: Host>(host: &H) -> Result<Value, HostError> {
    encode(&surface(host).await?)
}

pub(crate) async fn surface<H: Host>(host: &H) -> Result<UiSurface, HostError> {
    let studio = state::load(host).await?;
    let root: UiNode = match studio.active_view.as_str() {
        "plugins" => plugins_page::page(host, &studio).await,
        "settings" => settings_page::page(host, &studio).await,
        _ => chat::stage(host).await?,
    };
    Ok(UiSurface {
        id: SURFACE_ID.to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        slot: UiSlot::Named {
            name: "center_stage".to_owned(),
        },
        priority: PRIORITY,
        root,
    })
}