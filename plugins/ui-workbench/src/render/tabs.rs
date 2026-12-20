use nacho_contracts::ui::{
    Axis, ButtonVariant, Justify, NodeStyle, SurfaceBg, TextSize, UiNode, UiTone,
};
use serde_json::json;

use super::DrawerTabExt;
use crate::manifest::{ID, SERVICE};
use crate::nodes::{self, Action};
use crate::state::StudioState;

const TAB_HEIGHT: u16 = 32;
const SEGMENT_INSET: u16 = 4;
const ROW_HEIGHT: u16 = TAB_HEIGHT + 2 * SEGMENT_INSET;
const ROW_GAP: u16 = 4;
const HEADER_INSET: u16 = 8;

pub(super) fn header(
    studio: &StudioState,
    dirty: usize,
    active_agents: usize,
    extra_tabs: &[DrawerTabExt],
) -> UiNode {
    let tabs = vec![
        tab(studio, "changes", None, counted("Changes", dirty)),
        tab(studio, "files", None, "Files".into()),
        tab(studio, "agents", None, counted("Agents", active_agents)),
    ];
    let refresh = Action::new("workbench-refresh", SERVICE, "refresh")
        .icon("refresh-cw")
        .tooltip("Refresh Workbench")
        .variant(ButtonVariant::Icon)
        .payload(json!({ "session_id": studio.selected_session_id }))
        .build();
    let close = Action::new("workbench-close", "service.ui.shell", "close_drawer")
        .icon("x")
        .tooltip("Close Workbench")
        .variant(ButtonVariant::Icon)
        .build();
    let mut rows = vec![nodes::boxed(
        NodeStyle {
            height: Some(ROW_HEIGHT),
            ..nodes::inline_style(6)
        },
        vec![segments(tabs), refresh, close],
    )];
    for group in extra_tabs.chunks(3) {
        let buttons = group
            .iter()
            .map(|ext| tab(studio, &ext.id, Some(&ext.icon), ext.label.clone()));
        rows.push(nodes::boxed(
            NodeStyle {
                axis: Axis::Horizontal,
                height: Some(ROW_HEIGHT),
                ..NodeStyle::default()
            },
            vec![segments(buttons.collect())],
        ));
    }
    let height = 2 * HEADER_INSET + ROW_HEIGHT + (ROW_HEIGHT + ROW_GAP) * (rows.len() - 1) as u16;
    nodes::boxed(
        NodeStyle {
            height: Some(height),
            padding_x: Some(8),
            padding_y: Some(HEADER_INSET),
            gap: Some(ROW_GAP),
            ..NodeStyle::default()
        },
        rows,
    )
}

fn counted(label: &str, count: usize) -> String {
    if count == 0 {
        label.to_owned()
    } else {
        format!("{label} {count}")
    }
}

fn segments(buttons: Vec<UiNode>) -> UiNode {
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            bg: Some(SurfaceBg::Panel),
            radius: Some(10),
            padding_x: Some(SEGMENT_INSET),
            padding_y: Some(SEGMENT_INSET),
            gap: Some(2),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        buttons,
    )
}

fn tab(studio: &StudioState, name: &str, icon: Option<&str>, label: String) -> UiNode {
    let active = studio.drawer_is(name);
    let tone = if active {
        UiTone::Accent
    } else {
        UiTone::Muted
    };
    let title = if active {
        nodes::bold(label, TextSize::Xs, tone)
    } else {
        nodes::text(label, TextSize::Xs, tone)
    };
    let mut children = Vec::new();
    if let Some(icon) = icon {
        children.push(nodes::icon(icon, 13, tone));
    }
    children.push(nodes::single_line(title));
    UiNode::Clickable {
        id: format!("drawer-tab-{name}"),
        style: NodeStyle {
            justify: Some(Justify::Center),
            flex_grow: Some(1),
            height: Some(TAB_HEIGHT),
            bg: active.then_some(SurfaceBg::AccentSoft),
            radius: Some(6),
            ..nodes::inline_style(4)
        },
        active,
        service: SERVICE.into(),
        plugin_id: ID.into(),
        action_id: "set_drawer".into(),
        payload: json!({"drawer": name, "session_id": studio.selected_session_id}),
        children,
        context_menu: Vec::new(),
    }
}
