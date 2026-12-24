#[cfg(test)]
mod tests;

use nacho_contracts::ui::{
    Align, Axis, ButtonVariant, NodeStyle, OverflowMode, TextMotion, TextSize, UiMediaRule, UiNode,
    UiTone, WindowRegion,
};
use serde_json::json;

use super::StageBuildContext;
use crate::nodes::{self, Action};

pub(super) const SIDEBAR: &str = "service.ui.sidebar";
const TOOLS: &str = "workbench-frame";
const MENU: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20" aria-label="Menu"><path d="M1.5 6.5h17M1.5 13.5h11" stroke="currentColor" stroke-width="2" stroke-linecap="round"/></svg>"#;

pub(super) fn header(
    ctx: &StageBuildContext,
    title: &str,
    motion: Option<Box<TextMotion>>,
    parent: Option<&(String, String)>,
) -> UiNode {
    let sid = ctx.studio.selected_session_id.as_deref();
    let mut actions = vec![
        opener("conv-menu", "shell-rail", MENU, "Open menu"),
        heading(sid, title, motion),
    ];
    if ctx.drawer_nodes.iter().any(is_workbench) {
        actions.push(opener("conv-tools", TOOLS, "blocks", "Open tools"));
    }
    actions.push(
        Action::new("conv-new-thread", SIDEBAR, "new_thread")
            .plugin_id("nacho.ui.sidebar")
            .icon("square-pen")
            .tooltip("New thread")
            .variant(ButtonVariant::Icon)
            .disabled(!ctx.inputs.services.sidebar)
            .build(),
    );
    let bar = nodes::boxed(
        NodeStyle {
            key: Some("conversation-header".into()),
            axis: Axis::Horizontal,
            height: Some(52),
            align: Some(Align::Center),
            padding_x: Some(8),
            gap: Some(4),
            window_region: WindowRegion::Drag,
            media: vec![UiMediaRule {
                max_height: Some(479),
                height: Some(42),
                ..Default::default()
            }],
            ..Default::default()
        },
        actions,
    );
    with_extras(bar, parent, &ctx.header_extra)
}

fn is_workbench(node: &UiNode) -> bool {
    matches!(node, UiNode::Box { style, .. }
        if style.key.as_deref() == Some(TOOLS) && style.compact_pane.is_some())
}

fn opener(id: &str, key: &str, icon: &str, tooltip: &str) -> UiNode {
    Action::new(id, "client.pane", "open")
        .icon(icon)
        .tooltip(tooltip)
        .variant(ButtonVariant::Icon)
        .payload(json!({"key": key}))
        .build()
}

fn heading(sid: Option<&str>, title: &str, motion: Option<Box<TextMotion>>) -> UiNode {
    let mut label = nodes::bold(title, TextSize::Base, UiTone::Default);
    if let UiNode::RichText { truncate, .. } = &mut label {
        *truncate = true;
    }
    nodes::boxed(
        NodeStyle {
            key: sid.map(|id| format!("header-title-{id}")),
            text_motion: motion,
            flex_grow: Some(1),
            overflow: Some(OverflowMode::Hidden),
            ..Default::default()
        },
        vec![label],
    )
}

fn with_extras(bar: UiNode, parent: Option<&(String, String)>, extras: &[UiNode]) -> UiNode {
    if parent.is_none() && extras.is_empty() {
        return bar;
    }
    let mut items = Vec::new();
    if let Some((id, title)) = parent {
        items.push(super::parent_action(id, title));
    }
    items.extend_from_slice(extras);
    let row = nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            gap: Some(6),
            padding_x: Some(12),
            overflow: Some(OverflowMode::ScrollX),
            ..Default::default()
        },
        items,
    );
    nodes::boxed(NodeStyle::default(), vec![bar, row])
}
