use crate::manifest::{ID, UI_SERVICE};
use nacho_contracts::ui::*;
use serde_json::Value;

pub(super) fn row(justify: Justify, children: Vec<UiNode>) -> UiNode {
    UiNode::Box {
        style: NodeStyle {
            axis: Axis::Horizontal,
            gap: Some(8),
            align: Some(Align::Center),
            justify: Some(justify),
            ..Default::default()
        },
        children,
    }
}

pub(super) fn text(value: impl Into<String>, tone: UiTone) -> UiNode {
    UiNode::Text {
        value: value.into(),
        tone,
        bold: false,
    }
}

pub(super) fn display(value: &str, accent: bool, size: u16) -> UiNode {
    UiNode::Box {
        style: NodeStyle {
            font_family: Some(FontFamily::Serif),
            italic: Some(true),
            ..Default::default()
        },
        children: vec![UiNode::RichText {
            value: value.into(),
            size: TextSize::Xl,
            size_px: Some(size),
            tone: if accent {
                UiTone::Accent
            } else {
                UiTone::Default
            },
            bold: false,
            mono: false,
            truncate: false,
            color: None,
            weight: Some(FontWeightSpec::Normal),
        }],
    }
}

pub(super) fn icon(name: &str) -> UiNode {
    UiNode::Icon {
        name: name.into(),
        size: Some(26),
        tone: UiTone::Default,
        color: None,
    }
}

pub(super) fn heading(title: &str, subtitle: &str) -> UiNode {
    UiNode::Column {
        gap: 6,
        children: vec![display(title, false, 32), text(subtitle, UiTone::Muted)],
    }
}

pub(super) fn button(
    id: &str,
    label: &str,
    variant: ButtonVariant,
    icon: Option<&str>,
    fields: &[&str],
) -> UiNode {
    UiNode::ActionButton {
        hold_menu: Vec::new(),
        id: format!("setup-{id}"),
        label: Some(label.into()),
        icon: icon.map(str::to_owned),
        tooltip: None,
        variant,
        service: UI_SERVICE.into(),
        plugin_id: ID.into(),
        action_id: id.into(),
        payload: Value::Null,
        field_ids: fields.iter().map(|s| s.to_string()).collect(),
        disabled: false,
        loading: false,
    }
}

pub(super) fn primary(id: &str, label: &str) -> UiNode {
    button(id, label, ButtonVariant::Primary, None, &[])
}

pub(super) fn quiet(id: &str, label: &str) -> UiNode {
    button(id, label, ButtonVariant::Ghost, None, &[])
}

pub(super) fn footer(left: UiNode, right: UiNode) -> UiNode {
    row(Justify::Between, vec![left, right])
}

pub(super) fn input(field: &str, placeholder: &str, masked: bool, value: &str) -> UiNode {
    UiNode::TextInput {
        field_id: field.into(),
        placeholder: placeholder.into(),
        value: value.into(),
        icon: None,
        shortcut_hint: None,
        masked,
        service: UI_SERVICE.into(),
        plugin_id: ID.into(),
        submit_action: None,
    }
}
