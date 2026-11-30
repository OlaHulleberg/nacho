use nacho_contracts::ui::{UiNode, UiSlot, UiSurface};
use serde_json::Value;

use crate::api::PRIORITY;
use crate::host::{Host, HostError, encode};
use crate::manifest::{ID, SERVICE};
use crate::nodes;

pub(crate) const SURFACE_ID: &str = "nacho.ui.shell.window-root";

pub(crate) async fn render<H: Host>(_host: &H) -> Result<Value, HostError> {
    encode(&UiSurface {
        id: SURFACE_ID.to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        slot: UiSlot::WindowRoot,
        priority: PRIORITY,
        root: nodes::root(children()),
    })
}

fn children() -> Vec<UiNode> {
    vec![
        nodes::slot("left_rail"),
        nodes::stage(vec![nodes::slot("center_stage"), nodes::slot("status_bar")]),
    ]
}