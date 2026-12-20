use nacho_contracts::ui::{
    ActionMatch, Align, AnimationEasing, AnimationKind, AnimationSpec, Axis, ButtonVariant,
    ExitKind, ExitMotion, Justify, LayoutTransition, NodeStyle, SurfaceBg, TextSize, UiNode,
    UiTone,
};

use crate::manifest::ID;

const DRAWER_MS: u32 = 210;
const SUMMARY_ICON: u16 = 15;
const SUMMARY_GAP: u16 = 7;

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
            axis: Axis::Vertical,
            key: Some("workbench-frame".to_owned()),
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
            width: Some(354),
            full_height: true,
            justify: Some(Justify::Start),
            padding_x: Some(12),
            padding_y: Some(16),
            ..NodeStyle::default()
        },
        children: vec![card],
    }
}

pub(crate) fn boxed(style: NodeStyle, children: Vec<UiNode>) -> UiNode {
    UiNode::Box { style, children }
}

pub(crate) fn row(gap: u16, children: Vec<UiNode>) -> UiNode {
    UiNode::Row { gap, children }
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

fn inline_style(gap: u16) -> NodeStyle {
    NodeStyle {
        axis: Axis::Horizontal,
        gap: Some(gap),
        align: Some(Align::Center),
        ..NodeStyle::default()
    }
}

pub(crate) fn summary_style() -> NodeStyle {
    NodeStyle {
        padding_x: Some(8),
        padding_y: Some(6),
        gap: Some(4),
        radius: Some(8),
        ..NodeStyle::default()
    }
}

pub(crate) fn summary_icon(name: &str, tone: UiTone) -> UiNode {
    icon(name, SUMMARY_ICON, tone)
}

pub(crate) fn summary_header(title: Vec<UiNode>, trailing: Vec<UiNode>) -> UiNode {
    let mut children = vec![boxed(
        NodeStyle {
            flex_grow: Some(1),
            ..inline_style(SUMMARY_GAP)
        },
        title,
    )];
    if !trailing.is_empty() {
        children.push(boxed(inline_style(6), trailing));
    }
    boxed(
        NodeStyle {
            justify: Some(Justify::Between),
            ..inline_style(8)
        },
        children,
    )
}

pub(crate) fn summary_detail(leading: Option<&str>, label: UiNode) -> UiNode {
    let mut children = Vec::new();
    if let Some(name) = leading {
        children.push(summary_icon(name, UiTone::Muted));
    }
    children.push(label);
    boxed(
        NodeStyle {
            align: Some(Align::Start),
            padding_x: leading.is_none().then_some(SUMMARY_ICON + SUMMARY_GAP),
            ..inline_style(SUMMARY_GAP)
        },
        children,
    )
}

pub(crate) fn row_style() -> NodeStyle {
    NodeStyle {
        axis: Axis::Horizontal,
        gap: Some(8),
        align: Some(Align::Center),
        justify: Some(Justify::Between),
        ..summary_style()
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
