use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, Justify, NodeStyle, SurfaceBg, TextSize, UiNode, UiTone,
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
        tab(studio, "changes", "file-diff", counted("Changes", dirty)),
        tab(studio, "files", "folder", "Files".into()),
        tab(studio, "agents", "bot", counted("Agents", active_agents)),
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
            axis: Axis::Horizontal,
            gap: Some(6),
            height: Some(ROW_HEIGHT),
            align: Some(Align::Center),
            ..NodeStyle::default()
        },
        vec![segments(tabs), refresh, close],
    )];
    for group in extra_tabs.chunks(3) {
        let buttons = group
            .iter()
            .map(|ext| tab(studio, &ext.id, &ext.icon, ext.label.clone()));
        rows.push(nodes::boxed(
            NodeStyle {
                axis: Axis::Horizontal,
                height: Some(ROW_HEIGHT),
                ..NodeStyle::default()
            },
            vec![segments(buttons.collect())],
        ));
    }
    let height =
        2 * HEADER_INSET + ROW_HEIGHT + 1 + (ROW_HEIGHT + ROW_GAP) * (rows.len() - 1) as u16;
    nodes::boxed(
        NodeStyle {
            height: Some(height),
            padding_x: Some(8),
            padding_y: Some(HEADER_INSET),
            gap: Some(ROW_GAP),
            border: Some(BorderSide::Bottom),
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

fn tab(studio: &StudioState, name: &str, icon: &str, label: String) -> UiNode {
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
    UiNode::Clickable {
        id: format!("drawer-tab-{name}"),
        style: NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            justify: Some(Justify::Center),
            width: (name == "files").then_some(69),
            flex_grow: (name != "files").then_some(1),
            height: Some(TAB_HEIGHT),
            gap: Some(4),
            bg: active.then_some(SurfaceBg::AccentSoft),
            radius: Some(6),
            ..NodeStyle::default()
        },
        active,
        service: SERVICE.into(),
        plugin_id: ID.into(),
        action_id: "set_drawer".into(),
        payload: json!({"drawer": name, "session_id": studio.selected_session_id}),
        children: vec![nodes::icon(icon, 13, tone), title],
        context_menu: Vec::new(),
    }
}
