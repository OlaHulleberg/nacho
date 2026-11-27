use nacho_contracts::ui::{UiNode, UiSlot, UiSurface};
use serde_json::Value;

use crate::api::PRIORITY;
use crate::host::{Host, HostError, encode};
use crate::manifest::{ID, SERVICE};
use crate::nodes;
use crate::state::{self, CLOSED};

pub(crate) const SURFACE_ID: &str = "nacho.ui.shell.window-root";

pub(crate) async fn render<H: Host>(host: &H) -> Result<Value, HostError> {
    let studio = state::load(host).await?;
    let mut children: Vec<UiNode> = Vec::new();
    if studio.sidebar_open {
        children.push(nodes::slot("left_rail"));
    }
    children.push(nodes::stage(vec![nodes::slot("center_stage")]));
    if studio.drawer != CLOSED {
        children.push(nodes::slot("right_drawer"));
    }
    encode(&UiSurface {
        id: SURFACE_ID.to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        slot: UiSlot::WindowRoot,
        priority: PRIORITY,
        root: nodes::root(children),
    })
}
