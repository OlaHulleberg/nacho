use nacho_contracts::ui::{
    ActionMatch, Align, AnimationEasing, AnimationKind, AnimationSpec, Axis, ButtonVariant,
    CompactPane, CompactPlacement, ExitKind, ExitMotion, Justify, LayoutTransition, NodeStyle,
    SurfaceBg, TextSize, UiNode, UiTone,
};

use crate::manifest::ID;

const DRAWER_MS: u32 = 210;

fn pane_style() -> NodeStyle {
    NodeStyle {
        axis: Axis::Vertical,
        key: Some("workbench-frame".to_owned()),
        full_height: true,
        compact_pane: Some(Box::new(CompactPane {
            label: "Tools".into(),
            icon: "blocks".into(),
            placement: Some(CompactPlacement::Page),
            dismiss_on: vec![ActionMatch {
                service: "service.ui.shell".into(),
                action_id: "select_session".into(),
            }],
            ..Default::default()
        })),
        ..Default::default()
    }
}

pub(crate) fn page(children: Vec<UiNode>) -> UiNode {
    boxed(
        NodeStyle {
            bg: Some(SurfaceBg::Canvas),
            ..pane_style()
        },
        children,
    )
}

pub(crate) fn frame(children: Vec<UiNode>) -> UiNode {
    let card = UiNode::Box {
        style: NodeStyle {
            axis: Axis::Vertical,
            max_height_pct: Some(100),
            bg: Some(SurfaceBg::Card),
            radius: Some(14),
            animation: Some(AnimationSpec {
                kind: AnimationKind::SlideLeft,
                duration_ms: DRAWER_MS,
                easing: AnimationEasing::EaseOut,
                repeat: false,
                live: false,
            }),
            ..NodeStyle::default()
        },
        children,
    };
    UiNode::Box {
        style: NodeStyle {
            layout_transition: Some(Box::new(LayoutTransition {
                duration_ms: DRAWER_MS,
                on_action: None,
            })),
            exit: Some(Box::new(ExitMotion {
                kind: ExitKind::SlideRight,
                duration_ms: 160,
                collapse: false,
                on: vec![ActionMatch {
                    service: "service.ui.shell".to_owned(),
                    action_id: "close_drawer".to_owned(),
                }],
            })),
            action_preview: Some(Box::new(nacho_contracts::ui::ActionPreview::Replace {
                on: ["toggle_panel", "toggle_focus"]
                    .into_iter()
                    .map(|action_id| ActionMatch {
                        service: "service.ui.shell".into(),
                        action_id: action_id.into(),
                    })
                    .collect(),
                replacement: UiNode::Column {
                    gap: 0,
                    children: Vec::new(),
                },
            })),
            width: Some(354),
            justify: Some(Justify::Start),
            padding_x: Some(12),
            padding_y: Some(16),
            ..pane_style()
        },
        children: vec![card],
    }
}

pub(crate) fn disclosure(action: &str, expanded: bool, gap: u16, children: Vec<UiNode>) -> UiNode {
    boxed(
        NodeStyle {
            key: Some(format!("workbench-{action}")),
            gap: Some(gap),
            action_preview: Some(Box::new(nacho_contracts::ui::ActionPreview::Disclosure {
                on: ActionMatch {
                    service: crate::manifest::SERVICE.into(),
                    action_id: action.into(),
                },
                expanded,
            })),
            ..Default::default()
        },
        children,
    )
}

pub(crate) fn boxed(style: NodeStyle, children: Vec<UiNode>) -> UiNode {
    UiNode::Box { style, children }
}

pub(crate) fn row(gap: u16, children: Vec<UiNode>) -> UiNode {
    UiNode::Row { gap, children }
}

pub(crate) fn inline_style(gap: u16) -> NodeStyle {
    NodeStyle {
        axis: Axis::Horizontal,
        align: Some(Align::Center),
        gap: Some(gap),
        ..NodeStyle::default()
    }
}

pub(crate) fn summary_header(title: Vec<UiNode>, trailing: Option<UiNode>) -> UiNode {
    let mut children = vec![boxed(
        NodeStyle {
            flex_grow: Some(1),
            ..inline_style(7)
        },
        title,
    )];
    children.extend(trailing);
    boxed(
        NodeStyle {
            justify: Some(Justify::Between),
            ..inline_style(8)
        },
        children,
    )
}

pub(crate) fn summary_detail(icon_name: &str, label: UiNode) -> UiNode {
    boxed(
        NodeStyle {
            align: Some(Align::Start),
            ..inline_style(7)
        },
        vec![icon(icon_name, 15, UiTone::Muted), label],
    )
}

pub(crate) fn single_line(mut label: UiNode) -> UiNode {
    if let UiNode::RichText { truncate, .. } = &mut label {
        *truncate = true;
    }
    label
}

pub(crate) fn text(value: impl Into<String>, size: TextSize, tone: UiTone) -> UiNode {
    UiNode::RichText {
        value: value.into(),
        size,
        tone,
        bold: false,
        mono: false,
        truncate: false,
        color: None,
        size_px: None,
        weight: None,
    }
}

pub(crate) fn bold(value: impl Into<String>, size: TextSize, tone: UiTone) -> UiNode {
    UiNode::RichText {
        value: value.into(),
        size,
        tone,
        bold: true,
        mono: false,
        truncate: false,
        color: None,
        size_px: None,
        weight: None,
    }
}

pub(crate) fn mono(value: impl Into<String>, size: TextSize, tone: UiTone) -> UiNode {
    UiNode::RichText {
        value: value.into(),
        size,
        tone,
        bold: false,
        mono: true,
        truncate: false,
        color: None,
        size_px: None,
        weight: None,
    }
}

pub(crate) fn icon(name: &str, size: u16, tone: UiTone) -> UiNode {
    UiNode::Icon {
        name: name.to_owned(),
        size: Some(size),
        tone,
        color: None,
    }
}

pub(crate) fn badge(label: impl Into<String>, tone: UiTone) -> UiNode {
    UiNode::Badge {
        label: label.into(),
        tone,
    }
}

pub(crate) fn row_style() -> NodeStyle {
    NodeStyle {
        padding_x: Some(8),
        padding_y: Some(6),
        radius: Some(8),
        justify: Some(Justify::Between),
        ..inline_style(8)
    }
}

pub(crate) struct Action {
    id: String,
    service: String,
    action_id: String,
    variant: ButtonVariant,
    icon: Option<String>,
    label: Option<String>,
    tooltip: Option<String>,
    payload: serde_json::Value,
}

impl Action {
    pub(crate) fn new(id: &str, service: &str, action_id: &str) -> Self {
        Self {
            id: id.to_owned(),
            service: service.to_owned(),
            action_id: action_id.to_owned(),
            variant: ButtonVariant::Secondary,
            icon: None,
            label: None,
            tooltip: None,
            payload: serde_json::Value::Null,
        }
    }

    pub(crate) fn icon(mut self, name: &str) -> Self {
        self.icon = Some(name.to_owned());
        self
    }

    pub(crate) fn label(mut self, text: &str) -> Self {
        self.label = Some(text.to_owned());
        self
    }

    pub(crate) fn tooltip(mut self, text: &str) -> Self {
        self.tooltip = Some(text.to_owned());
        self
    }

    pub(crate) fn variant(mut self, variant: ButtonVariant) -> Self {
        self.variant = variant;
        self
    }

    pub(crate) fn payload(mut self, payload: serde_json::Value) -> Self {
        self.payload = payload;
        self
    }

    pub(crate) fn build(self) -> UiNode {
        UiNode::ActionButton {
            hold_menu: Vec::new(),
            id: self.id,
            label: self.label,
            icon: self.icon,
            tooltip: self.tooltip,
            variant: self.variant,
            service: self.service,
            plugin_id: ID.to_owned(),
            action_id: self.action_id,
            payload: self.payload,
            field_ids: Vec::new(),
            disabled: false,
            loading: false,
        }
    }
}

pub(crate) struct ListEntry {
    id: String,
    title: String,
    icon: Option<String>,
    subtitle: Option<String>,
    badge: Option<String>,
    trailing: Option<String>,
    active: bool,
    service: String,
    action_id: String,
    payload: serde_json::Value,
}

impl ListEntry {
    pub(crate) fn new(id: &str, path: &str) -> Self {
        let (title, subtitle) = match path.rsplit_once('/') {
            Some((parent, name)) if path.chars().count() > 23 => (name, Some(parent.to_owned())),
            _ => (path, None),
        };
        Self {
            id: id.to_owned(),
            title: title.to_owned(),
            icon: None,
            subtitle,
            badge: None,
            trailing: None,
            active: false,
            service: String::new(),
            action_id: String::new(),
            payload: serde_json::Value::Null,
        }
    }

    pub(crate) fn icon(mut self, name: &str) -> Self {
        self.icon = Some(name.to_owned());
        self
    }

    pub(crate) fn badge(mut self, text: Option<&str>) -> Self {
        self.badge = text.map(str::to_owned);
        self
    }

    pub(crate) fn trailing(mut self, text: Option<&str>) -> Self {
        self.trailing = text.map(str::to_owned);
        self
    }

    pub(crate) fn active(mut self, active: bool) -> Self {
        self.active = active;
        self
    }

    pub(crate) fn action(mut self, service: &str, action_id: &str) -> Self {
        self.service = service.to_owned();
        self.action_id = action_id.to_owned();
        self
    }

    pub(crate) fn payload(mut self, payload: serde_json::Value) -> Self {
        self.payload = payload;
        self
    }

    pub(crate) fn build(self) -> UiNode {
        UiNode::ListItem {
            id: self.id,
            icon: self.icon,
            title: self.title,
            subtitle: self.subtitle,
            trailing: self.trailing,
            badge: self.badge,
            active: self.active,
            service: self.service,
            plugin_id: ID.to_owned(),
            action_id: self.action_id,
            payload: self.payload,
        }
    }
}
