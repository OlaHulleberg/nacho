use nacho_contracts::services;
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, DropdownItem, DropdownTriggerStyle, FontFamily,
    FontWeightSpec, Justify, MenuPlacement, NodeStyle, SurfaceBg, TextSize, UiNode, UiTone,
};
use serde_json::Value;

use crate::manifest::ID;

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

pub(super) fn section_header(title: UiNode, control: UiNode) -> UiNode {
    UiNode::Row {
        gap: 8,
        children: vec![title, UiNode::Spacer, control],
    }
}

pub(crate) fn heading(label: &str, size_px: u16) -> UiNode {
    boxed(
        NodeStyle {
            font_family: Some(FontFamily::Serif),
            ..NodeStyle::default()
        },
        vec![UiNode::RichText {
            value: label.to_owned(),
            size: TextSize::Lg,
            tone: UiTone::Default,
            bold: false,
            mono: false,
            truncate: false,
            color: None,
            size_px: Some(size_px),
            weight: Some(FontWeightSpec::Medium),
        }],
    )
}

pub(crate) fn icon(name: &str, size: u16, tone: UiTone) -> UiNode {
    UiNode::Icon {
        name: name.to_owned(),
        size: Some(size),
        tone,
        color: None,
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

pub(crate) fn hero_num(value: impl Into<String>, size_px: u16) -> UiNode {
    UiNode::RichText {
        value: value.into(),
        size: TextSize::Xl,
        tone: UiTone::Default,
        bold: true,
        mono: true,
        truncate: false,
        color: None,
        size_px: Some(size_px),
        weight: Some(FontWeightSpec::Semibold),
    }
}

pub(crate) fn badge(label: impl Into<String>, tone: UiTone) -> UiNode {
    UiNode::Badge {
        label: label.into(),
        tone,
    }
}

pub(crate) fn icon_btn(
    id: &str,
    icon: &str,
    tooltip: &str,
    action_id: &str,
    payload: Value,
) -> UiNode {
    UiNode::ActionButton {
        id: id.to_owned(),
        label: None,
        icon: Some(icon.to_owned()),
        tooltip: Some(tooltip.to_owned()),
        variant: ButtonVariant::Icon,
        service: services::USAGE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: action_id.to_owned(),
        payload,
        field_ids: Vec::new(),
        disabled: false,
        loading: false,
    }
}

pub(crate) struct SegItem {
    pub id: String,
    pub label: String,
    pub active: bool,
    pub action_id: String,
    pub payload: Value,
}

pub(crate) fn segmented(items: Vec<SegItem>) -> UiNode {
    let children = items
        .into_iter()
        .map(|item| UiNode::ActionButton {
            id: item.id,
            tooltip: crate::shortcuts::tooltip(&item.action_id, &item.label, item.active),
            label: Some(item.label),
            icon: None,
            variant: if item.active {
                ButtonVariant::Secondary
            } else {
                ButtonVariant::Ghost
            },
            service: services::USAGE.to_owned(),
            plugin_id: ID.to_owned(),
            action_id: item.action_id,
            payload: item.payload,
            field_ids: Vec::new(),
            disabled: false,
            loading: false,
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
            radius: Some(9),
            ..NodeStyle::default()
        },
        children,
    )
}

pub(crate) fn dropdown_item(
    id: &str,
    label: &str,
    active: bool,
    action_id: &str,
    payload: Value,
) -> DropdownItem {
    DropdownItem {
        id: id.to_owned(),
        label: label.to_owned(),
        subtitle: None,
        icon: None,
        badge: None,
        group: None,
        group_icon: None,
        subgroup: None,
        subgroup_icon: None,
        detail: None,
        divider: Default::default(),
        active,
        disabled: false,
        tone: UiTone::Default,
        service: services::USAGE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: action_id.to_owned(),
        payload,
        pin: None,
    }
}

pub(crate) fn filter_dropdown(id: &str, label: &str, items: Vec<DropdownItem>) -> UiNode {
    boxed(
        NodeStyle {
            max_width: Some(164),
            ..NodeStyle::default()
        },
        vec![UiNode::Dropdown {
            id: id.to_owned(),
            search_placeholder: None,
            label: label.to_owned(),
            subtitle: None,
            icon: None,
            avatar: None,
            status_tone: None,
            variant: ButtonVariant::Ghost,
            trigger_style: DropdownTriggerStyle::Default,
            placement: MenuPlacement::Bottom,
            menu_animation: None,
            items,
            side_panel: None,
            header_action: None,
            rail_actions: Vec::new(),
            on_open_action: None,
        }],
    )
}

pub(crate) fn card(children: Vec<UiNode>) -> UiNode {
    boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(12),
            padding_x: Some(16),
            padding_y: Some(16),
            bg: Some(SurfaceBg::Card),
            border: Some(BorderSide::All),
            radius: Some(12),
            ..NodeStyle::default()
        },
        children,
    )
}
