use std::collections::BTreeSet;

use nacho_contracts::ui::{
    ActionMatch, ActionPreview, AnimationEasing, AnimationKind, AnimationSpec, Axis, CompactPane,
    CompactPlacement, LayoutTransition, NodeStyle, ScrollMode, SurfaceBg, UiActionTarget, UiNode,
    WidthResize, WindowRegion,
};

use crate::manifest::{ID, SERVICE};
use crate::state::{MAX_RAIL_WIDTH, MIN_RAIL_WIDTH, StudioState};

pub(crate) fn root(children: Vec<UiNode>) -> UiNode {
    UiNode::Box {
        style: NodeStyle {
            key: Some("shell-root".into()),
            axis: Axis::Horizontal,
            full_height: true,
            bg: Some(SurfaceBg::Canvas),
            ..NodeStyle::default()
        },
        children,
    }
}

fn align_chrome(panes: &mut [UiNode]) {
    if let Some(UiNode::Box { children, .. }) = panes.first_mut()
        && let Some(UiNode::Box { style, .. }) = children.first_mut()
        && style.window_region == WindowRegion::Drag
        && style.axis == Axis::Horizontal
        && matches!(style.height, Some(32..=64))
    {
        style.height = Some(46);
    }
}

pub(crate) fn rail(children: Vec<UiNode>, studio: &StudioState, compact: bool) -> Option<UiNode> {
    let mut rail = compose_rail(children, compact || studio.sidebar_open)?;
    if let UiNode::Box { style, .. } = &mut rail {
        if compact {
            style.key = Some("shell-rail".into());
        }
        style.compact_pane = Some(Box::new(CompactPane {
            label: "Threads".into(),
            icon: "layers".into(),
            placement: compact.then_some(CompactPlacement::Drawer),
            dismiss_on: [
                (SERVICE, "select_session"),
                (SERVICE, "set_view"),
                ("service.ui.sidebar", "new_thread"),
                ("service.ui.sidebar", "pick_thread"),
            ]
            .into_iter()
            .map(|(service, action_id)| ActionMatch {
                service: service.into(),
                action_id: action_id.into(),
            })
            .collect(),
            ..Default::default()
        }));
    }
    if !compact
        && studio.sidebar_open
        && let UiNode::Box { style, .. } = &mut rail
        && let Some(width) = style.width
        && width >= MIN_RAIL_WIDTH
        && style.resize_width.is_none()
    {
        style.width = Some(
            studio
                .sidebar_width
                .unwrap_or(width)
                .clamp(MIN_RAIL_WIDTH, MAX_RAIL_WIDTH),
        );
        style.resize_width = Some(Box::new(WidthResize {
            min_px: MIN_RAIL_WIDTH,
            max_px: MAX_RAIL_WIDTH,
            min_remaining_px: 400,
            default_px: width,
            on_resize: UiActionTarget {
                service: SERVICE.into(),
                plugin_id: ID.into(),
                action_id: "resize_sidebar".into(),
                payload: Default::default(),
            },
        }));
    }
    Some(rail)
}

fn compose_rail(mut children: Vec<UiNode>, expanded: bool) -> Option<UiNode> {
    children.retain(|node| !matches!(node, UiNode::Spacer));
    if children.is_empty() {
        return None;
    }
    align_chrome(&mut children);
    let mut width = if expanded { 252 } else { 48 };
    if let [UiNode::Box { style, .. }] = children.as_mut_slice() {
        style.key.get_or_insert_with(|| "shell-rail".into());
        style.width.get_or_insert(width);
        return children.pop();
    }
    for node in &mut children {
        if let UiNode::Box { style, .. } = node
            && style.full_height
        {
            width = style.width.take().unwrap_or(width);
            style.full_height = false;
            style.flex_grow = Some(1);
        }
    }
    Some(UiNode::Box {
        style: NodeStyle {
            key: Some("shell-rail".into()),
            width: Some(width),
            full_height: true,
            gap: Some(8),
            ..NodeStyle::default()
        },
        children,
    })
}

pub(crate) fn stage(studio: &StudioState, mut main: Vec<UiNode>, mut bar: Vec<UiNode>) -> UiNode {
    let view = &studio.active_view;
    main.retain(|node| !matches!(node, UiNode::Spacer));
    bar.retain(|node| !matches!(node, UiNode::Spacer));
    align_chrome(&mut main);
    let moves_content = main.iter_mut().any(prepare_column);
    let compact_pane = (!main.is_empty()).then(|| {
        let (label, icon) = match view.as_str() {
            crate::state::CHAT => ("Chat", "message-circle-more"),
            "settings" => ("Settings", "settings-2"),
            "plugins" => ("Plugins", "puzzle"),
            _ => ("Content", "panels-top-left"),
        };
        Box::new(CompactPane {
            back: back_target(studio),
            label: label.into(),
            icon: icon.into(),
            primary_selection: Some(format!(
                "{view}:{:?}:{}",
                studio.selected_session_id, studio.settings_tab
            )),
            ..Default::default()
        })
    });
    main.extend(bar);
    UiNode::Box {
        style: NodeStyle {
            key: Some(format!("shell-stage-{view}")),
            action_preview: Some(navigation_preview()),
            compact_pane,
            layout_transition: (!moves_content).then(relocation),
            axis: Axis::Vertical,
            flex_grow: Some(1),
            full_height: true,
            bg: Some(SurfaceBg::Canvas),
            animation: Some(AnimationSpec {
                kind: AnimationKind::FadeIn,
                duration_ms: 140,
                easing: AnimationEasing::EaseOut,
                repeat: false,
                live: false,
            }),
            ..NodeStyle::default()
        },
        children: main,
    }
}

fn navigation_preview() -> Box<ActionPreview> {
    let on = [
        (SERVICE, "set_view"),
        (SERVICE, "back"),
        (SERVICE, "select_session"),
        ("service.ui.sidebar", "new_thread"),
        ("service.ui.sidebar", "pick_thread"),
    ]
    .into_iter()
    .map(|(service, action_id)| ActionMatch {
        service: service.into(),
        action_id: action_id.into(),
    })
    .collect();
    Box::new(ActionPreview::Navigate {
        on,
        placeholder: UiNode::Box {
            style: NodeStyle {
                flex_grow: Some(1),
                align: Some(nacho_contracts::ui::Align::Center),
                justify: Some(nacho_contracts::ui::Justify::Center),
                ..Default::default()
            },
            children: vec![UiNode::Spinner {
                label: None,
                size: Some(22),
            }],
        },
    })
}

fn back_target(studio: &StudioState) -> Option<UiActionTarget> {
    let (action, payload) = match studio.active_view.as_str() {
        crate::state::CHAT => return None,
        "settings" if studio.settings_tab != "__index" => (
            "set_view",
            serde_json::json!({"view": "settings", "tab": "__index"}),
        ),
        _ => ("back", serde_json::json!({})),
    };
    Some(UiActionTarget {
        service: SERVICE.into(),
        plugin_id: ID.into(),
        action_id: action.into(),
        payload,
    })
}

fn relocation() -> Box<LayoutTransition> {
    Box::new(LayoutTransition {
        duration_ms: 210,
        on_action: None,
    })
}

fn prepare_column(node: &mut UiNode) -> bool {
    match node {
        UiNode::Box { style, children } => {
            if let Some(preview) = &style.submit_preview
                && let [UiNode::Box { style: column, .. }] = children.as_mut_slice()
                && column.center_x
            {
                column
                    .key
                    .get_or_insert_with(|| format!("shell-preview-{}", preview.field_id));
                column.layout_transition.get_or_insert_with(relocation);
                return true;
            }
            style.layout_transition.is_some() || children.iter_mut().any(prepare_column)
        }
        UiNode::Composer { .. }
        | UiNode::Scroll {
            mode: ScrollMode::VirtualizedTail,
            ..
        } => true,
        UiNode::Column { children, .. } | UiNode::Row { children, .. } => {
            children.iter_mut().any(prepare_column)
        }
        _ => false,
    }
}

pub(crate) fn lift_overlays(nodes: &mut Vec<UiNode>, layers: &mut Vec<UiNode>) {
    let mut inline = Vec::with_capacity(nodes.len());
    for mut node in nodes.drain(..) {
        match &mut node {
            UiNode::Overlay { .. } => {
                layers.push(node);
                continue;
            }
            UiNode::Box { children, .. } | UiNode::Column { children, .. } => {
                layers.extend(
                    children.extract_if(.., |child| matches!(child, UiNode::Overlay { .. })),
                );
            }
            _ => {}
        }
        inline.push(node);
    }
    *nodes = inline;
}

pub(crate) fn overlay_stack(mut layers: Vec<UiNode>) -> Vec<UiNode> {
    let mut seen = BTreeSet::new();
    layers.reverse();
    layers.retain(|node| match node {
        UiNode::Spacer => false,
        UiNode::Overlay { id, children, .. } => {
            seen.insert(id.clone()) && children.iter().any(|n| !matches!(n, UiNode::Spacer))
        }
        _ => true,
    });
    layers.reverse();
    layers
}
