use nacho_contracts::ui::{
    Axis, ButtonVariant, Justify, NodeStyle, OverflowMode, SurfaceBg, TextSize, UiNode, UiTone,
    WindowRegion,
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
    let scrolling = studio.compact && !extra_tabs.is_empty();
    let tabs = vec![
        tab(
            studio,
            "changes",
            None,
            counted("Changes", dirty),
            scrolling,
        ),
        tab(studio, "files", None, "Files".into(), scrolling),
        tab(
            studio,
            "agents",
            None,
            counted("Agents", active_agents),
            scrolling,
        ),
    ];
    let refresh = Action::new("workbench-refresh", SERVICE, "refresh")
        .icon("refresh-cw")
        .tooltip("Refresh Workbench")
        .variant(ButtonVariant::Icon)
        .payload(studio.payload(json!({})))
        .build();
    if studio.compact {
        return page_header(studio, tabs, extra_tabs, refresh);
    }
    drawer_header(studio, tabs, extra_tabs, refresh)
}

fn drawer_header(
    studio: &StudioState,
    tabs: Vec<UiNode>,
    extra_tabs: &[DrawerTabExt],
    refresh: UiNode,
) -> UiNode {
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
            .map(|ext| tab(studio, &ext.id, Some(&ext.icon), ext.label.clone(), false));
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

fn page_header(
    studio: &StudioState,
    mut tabs: Vec<UiNode>,
    extra_tabs: &[DrawerTabExt],
    refresh: UiNode,
) -> UiNode {
    let back = Action::new("workbench-back", "client.pane", "close")
        .icon("arrow-left")
        .tooltip("Back to chat")
        .variant(ButtonVariant::Icon)
        .payload(json!({}))
        .build();
    let bar = nodes::boxed(
        NodeStyle {
            height: Some(50),
            window_region: WindowRegion::Drag,
            ..nodes::inline_style(4)
        },
        vec![
            back,
            nodes::bold("Tools", TextSize::Base, UiTone::Default),
            UiNode::Spacer,
            refresh,
        ],
    );
    tabs.extend(
        extra_tabs
            .iter()
            .map(|ext| tab(studio, &ext.id, Some(&ext.icon), ext.label.clone(), true)),
    );
    let strip = nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            height: Some(48),
            radius: Some(12),
            bg: Some(SurfaceBg::Panel),
            padding_y: Some(4),
            padding_x: Some(4),
            gap: Some(2),
            overflow: Some(OverflowMode::ScrollX),
            ..Default::default()
        },
        tabs,
    );
    nodes::boxed(
        NodeStyle {
            padding_x: Some(10),
            height: Some(104),
            ..Default::default()
        },
        vec![bar, strip],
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

fn tab(
    studio: &StudioState,
    name: &str,
    icon: Option<&str>,
    label: String,
    scrolling: bool,
) -> UiNode {
    let active = studio.drawer_is(name);
    let mut button = tab_state(studio, name, icon, &label, (scrolling, active));
    if let UiNode::Clickable { style, .. } = &mut button {
        style.action_preview = Some(Box::new(nacho_contracts::ui::ActionPreview::Choice {
            group: Some("workbench-tabs".into()),
            alternate: tab_state(studio, name, icon, &label, (scrolling, !active)),
        }));
    }
    button
}

fn tab_state(
    studio: &StudioState,
    name: &str,
    icon: Option<&str>,
    label: &str,
    (scrolling, active): (bool, bool),
) -> UiNode {
    let tone = if active {
        UiTone::Accent
    } else {
        UiTone::Muted
    };
    let size = if studio.compact {
        TextSize::Sm
    } else {
        TextSize::Xs
    };
    let width = scrolling.then(|| {
        let text = label.chars().count().min(24) as u16 * 8;
        (text + if icon.is_some() { 44 } else { 24 }).max(76)
    });
    let title = if active {
        nodes::bold(label, size, tone)
    } else {
        nodes::text(label, size, tone)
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
            width,
            flex_grow: (!scrolling).then_some(1),
            height: Some(if studio.compact { 40 } else { TAB_HEIGHT }),
            bg: active.then_some(SurfaceBg::AccentSoft),
            radius: Some(6),
            ..nodes::inline_style(4)
        },
        active,
        service: SERVICE.into(),
        plugin_id: ID.into(),
        action_id: "set_drawer".into(),
        payload: studio.payload(json!({"drawer": name})),
        children,
        context_menu: Vec::new(),
    }
}
