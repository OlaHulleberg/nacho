use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use nacho_contracts::ui::{
    Align, AnimationEasing, AnimationKind, AnimationSpec, Axis, BorderSide, ButtonVariant, Justify,
    NodeStyle, SurfaceBg, TextSize, UiNode, UiTone,
};

use crate::manifest::ID;

pub(crate) fn panel(children: Vec<UiNode>) -> UiNode {
    UiNode::Box {
        style: NodeStyle {
            axis: Axis::Vertical,
            width: Some(264),
            full_height: true,
            bg: Some(SurfaceBg::Panel),
            border: Some(BorderSide::Right),
            animation: Some(AnimationSpec {
                kind: AnimationKind::SlideRight,
                duration_ms: 160,
                easing: AnimationEasing::EaseOut,
                repeat: false,
            }),
            ..NodeStyle::default()
        },
        children,
    }
}

pub(crate) fn boxed(style: NodeStyle, children: Vec<UiNode>) -> UiNode {
    UiNode::Box { style, children }
}

pub(crate) fn row(gap: u16, children: Vec<UiNode>) -> UiNode {
    UiNode::Row { gap, children }
}

pub(crate) fn label(value: impl Into<String>, size: TextSize, tone: UiTone, bold: bool) -> UiNode {
    UiNode::RichText {
        value: value.into(),
        size,
        tone,
        bold,
        mono: false,
    }
}

pub(crate) fn icon(name: &str, size: u16, tone: UiTone) -> UiNode {
    UiNode::Icon {
        name: name.to_owned(),
        size: Some(size),
        tone,
    }
}

pub(crate) fn bar_style(height: u16) -> NodeStyle {
    NodeStyle {
        axis: Axis::Horizontal,
        height: Some(height),
        align: Some(Align::Center),
        justify: Some(Justify::Between),
        ..NodeStyle::default()
    }
}

pub(crate) struct Action {
    id: String,
    service: String,
    action_id: String,
    variant: ButtonVariant,
    icon: Option<String>,
    label: Option<String>,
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
            variant: self.variant,
            service: self.service,
            plugin_id: ID.to_owned(),
            action_id: self.action_id,
            payload: self.payload,
            field_ids: Vec::new(),
            disabled: false,
        }
    }
}

pub(crate) struct ListEntry {
    id: String,
    title: String,
    icon: Option<String>,
    subtitle: Option<String>,
    active: bool,
    service: String,
    action_id: String,
    payload: serde_json::Value,
}

impl ListEntry {
    pub(crate) fn new(id: &str, title: &str) -> Self {
        Self {
            id: id.to_owned(),
            title: title.to_owned(),
            icon: None,
            subtitle: None,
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

    pub(crate) fn subtitle(mut self, text: Option<&str>) -> Self {
        self.subtitle = text.map(str::to_owned);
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
            trailing: None,
            badge: None,
            active: self.active,
            service: self.service,
            plugin_id: ID.to_owned(),
            action_id: self.action_id,
            payload: self.payload,
        }
    }
}

pub(crate) fn hash_id(prefix: &str, seed: &str) -> String {
    let mut hasher = DefaultHasher::new();
    seed.hash(&mut hasher);
    format!("{prefix}-{:016x}", hasher.finish())
}