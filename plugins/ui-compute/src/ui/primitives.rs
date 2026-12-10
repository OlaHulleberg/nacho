use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, Justify, NodeStyle, SurfaceBg, TextSize, UiNode, UiTone,
};
use serde_json::Value;

use crate::manifest::{ID, UI_SERVICE};

pub(crate) struct Btn<'a> {
    id: String,
    label: Option<String>,
    icon: Option<&'a str>,
    tooltip: Option<String>,
    variant: ButtonVariant,
    service: &'a str,
    plugin_id: &'a str,
    action_id: &'a str,
    payload: Value,
    field_ids: Vec<String>,
    disabled: bool,
}

impl<'a> Btn<'a> {
    pub(crate) fn ui(id: impl Into<String>, action_id: &'a str) -> Self {
        Self {
            id: id.into(),
            label: None,
            icon: None,
            tooltip: None,
            variant: ButtonVariant::Secondary,
            service: UI_SERVICE,
            plugin_id: ID,
            action_id,
            payload: Value::Null,
            field_ids: Vec::new(),
            disabled: false,
        }
    }

    pub(crate) fn target(mut self, service: &'a str, plugin_id: &'a str) -> Self {
        self.service = service;
        self.plugin_id = plugin_id;
        self
    }

    pub(crate) fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub(crate) fn icon(mut self, icon: &'a str) -> Self {
        self.icon = Some(icon);
        self
    }

    pub(crate) fn tooltip(mut self, tip: impl Into<String>) -> Self {
        self.tooltip = Some(tip.into());
        self
    }

    pub(crate) fn variant(mut self, variant: ButtonVariant) -> Self {
        self.variant = variant;
        self
    }

    pub(crate) fn payload(mut self, payload: Value) -> Self {
        self.payload = payload;
        self
    }

    pub(crate) fn fields(mut self, field_ids: Vec<String>) -> Self {
        self.field_ids = field_ids;
        self
    }

    pub(crate) fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub(crate) fn build(self) -> UiNode {
        UiNode::ActionButton {
            id: self.id,
            label: self.label,
            icon: self.icon.map(str::to_owned),
            tooltip: self.tooltip,
            variant: self.variant,
            service: self.service.to_owned(),
            plugin_id: self.plugin_id.to_owned(),
            action_id: self.action_id.to_owned(),
            payload: self.payload,
            field_ids: self.field_ids,
            disabled: self.disabled,
        }
    }
}

pub(crate) struct SegItem {
    pub id: String,
    pub label: String,
    pub active: bool,
    pub action_id: String,
    pub payload: Value,
    pub service: String,
    pub plugin_id: String,
}

impl SegItem {
    pub(crate) fn ui(
        id: impl Into<String>,
        label: impl Into<String>,
        active: bool,
        action_id: impl Into<String>,
        payload: Value,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            active,
            action_id: action_id.into(),
            payload,
            service: UI_SERVICE.to_owned(),
            plugin_id: ID.to_owned(),
        }
    }
}

pub(crate) fn segmented(items: Vec<SegItem>) -> UiNode {
    let children = items
        .into_iter()
        .map(|item| UiNode::Clickable {
            id: item.id,
            style: NodeStyle {
                axis: Axis::Horizontal,
                align: Some(Align::Center),
                justify: Some(Justify::Center),
                padding_x: Some(10),
                padding_y: Some(4),
                radius: Some(6),
                bg: if item.active {
                    Some(SurfaceBg::Hover)
                } else {
                    Some(SurfaceBg::Transparent)
                },
                ..NodeStyle::default()
            },
            active: item.active,
            service: item.service,
            plugin_id: item.plugin_id,
            action_id: item.action_id,
            payload: item.payload,
            children: vec![text(
                item.label,
                TextSize::Xs,
                if item.active {
                    UiTone::Default
                } else {
                    UiTone::Muted
                },
            )],
            context_menu: Vec::new(),
        })
        .collect();
    boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            gap: Some(2),
            padding_x: Some(3),
            padding_y: Some(3),
            bg: Some(SurfaceBg::Panel),
            border: Some(BorderSide::All),
            radius: Some(8),
            ..NodeStyle::default()
        },
        children,
    )
}

pub(crate) fn icon_badge(icon_name: &str) -> UiNode {
    boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            width: Some(30),
            height: Some(30),
            align: Some(Align::Center),
            justify: Some(Justify::Center),
            bg: Some(SurfaceBg::Card),
            border: Some(BorderSide::All),
            radius: Some(7),
            ..NodeStyle::default()
        },
        vec![UiNode::Icon {
            name: icon_name.to_owned(),
            size: Some(14),
            tone: UiTone::Muted,
            color: None,
        }],
    )
}

pub(crate) fn hairline_row(children: Vec<UiNode>) -> UiNode {
    boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            gap: Some(12),
            padding_y: Some(13),
            border: Some(BorderSide::Bottom),
            ..NodeStyle::default()
        },
        children,
    )
}

pub(crate) fn boxed(style: NodeStyle, children: Vec<UiNode>) -> UiNode {
    UiNode::Box { style, children }
}

pub(crate) fn hrow(gap: u16, justify: Justify, children: Vec<UiNode>) -> UiNode {
    boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            gap: Some(gap),
            align: Some(Align::Center),
            justify: Some(justify),
            ..NodeStyle::default()
        },
        children,
    )
}

pub(crate) fn vcol(gap: u16, children: Vec<UiNode>) -> UiNode {
    boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(gap),
            ..NodeStyle::default()
        },
        children,
    )
}

pub(crate) fn text(value: impl Into<String>, size: TextSize, tone: UiTone) -> UiNode {
    UiNode::RichText {
        value: value.into(),
        size,
        tone,
        bold: false,
        mono: false,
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
        color: None,
        size_px: None,
        weight: None,
    }
}
