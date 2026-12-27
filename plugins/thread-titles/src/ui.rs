use nacho_contracts::providers::ProviderStateRes;
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, DropdownItem, FontFamily, FontWeightSpec, Justify,
    NodeStyle, SurfaceBg, TextSize, UiNode, UiSurface, UiTone,
};
use serde_json::{Value, json};

use crate::manifest::{ID, SURFACE, UI_SERVICE};
use crate::models;
use crate::settings::{FIELD, Mode, Settings};

pub(crate) fn surface(prefs: &Settings, state: Option<&ProviderStateRes>) -> UiSurface {
    let mut rows = vec![mode_row(prefs, state)];
    if prefs.mode == Mode::Specific {
        rows.extend([UiNode::Divider, model_row(prefs, state)]);
    }
    rows.extend([UiNode::Divider, instructions(&prefs.instructions)]);
    let group = UiNode::Box {
        style: NodeStyle {
            axis: Axis::Vertical,
            radius: Some(10),
            bg: Some(SurfaceBg::Card),
            border: Some(BorderSide::All),
            ..Default::default()
        },
        children: rows,
    };
    let title = UiNode::Box {
        style: NodeStyle {
            font_family: Some(FontFamily::Serif),
            ..Default::default()
        },
        children: vec![text("Thread Titles", TextSize::Xl, UiTone::Default)],
    };
    let intro = text(
        "Choose how to name new threads from your first message.",
        TextSize::Xs,
        UiTone::Muted,
    );
    UiSurface {
        id: SURFACE.into(),
        plugin_id: ID.into(),
        service: UI_SERVICE.into(),
        priority: 100,
        root: column(16, vec![column(4, vec![title, intro]), group]),
    }
}

fn mode_row(prefs: &Settings, state: Option<&ProviderStateRes>) -> UiNode {
    let modes = [
        (Mode::Auto, "Auto (fastest connected)"),
        (Mode::Specific, "Specific model"),
        (Mode::Off, "Off"),
    ];
    let items = modes
        .into_iter()
        .map(|(mode, label)| item("set_mode", label, json!(mode), mode == prefs.mode))
        .collect();
    let note = match prefs.mode {
        Mode::Auto => state
            .and_then(|s| {
                models::ranked(s, prefs)
                    .first()
                    .map(|c| format!("Using {}", c.label(s)))
            })
            .unwrap_or_else(|| "Waiting for a connected model.".into()),
        Mode::Specific => "Use one model for every title.".into(),
        Mode::Off => "You can still regenerate a title from the sidebar.".into(),
    };
    setting(
        "Mode",
        &note,
        dropdown("title-mode", items, "Choose a mode"),
    )
}

fn model_row(prefs: &Settings, state: Option<&ProviderStateRes>) -> UiNode {
    let items: Vec<_> = state
        .into_iter()
        .flat_map(|s| {
            models::choices(s).into_iter().map(move |choice| {
                item(
                    "set_model",
                    &choice.label(s),
                    json!(choice),
                    prefs.selection.as_ref() == Some(&choice),
                )
            })
        })
        .collect();
    let note = if items.is_empty() {
        "Connect a model in Agents to get started."
    } else if prefs.selection.is_some() && !items.iter().any(|item| item.active) {
        "Your saved model is unavailable."
    } else {
        "Choose a connected provider and model."
    };
    setting(
        "Model",
        note,
        dropdown("title-model", items, "Choose a model"),
    )
}

fn instructions(value: &str) -> UiNode {
    let input = UiNode::TextInput {
        field_id: FIELD.into(),
        placeholder: "For example, start with a verb".into(),
        value: value.into(),
        icon: None,
        shortcut_hint: None,
        masked: false,
        service: UI_SERVICE.into(),
        plugin_id: ID.into(),
        submit_action: Some("save_instructions".into()),
    };
    let save = UiNode::ActionButton {
        hold_menu: Vec::new(),
        id: "save-title-instructions".into(),
        label: Some("Save".into()),
        icon: None,
        tooltip: None,
        variant: ButtonVariant::Secondary,
        service: UI_SERVICE.into(),
        plugin_id: ID.into(),
        action_id: "save_instructions".into(),
        payload: json!({}),
        field_ids: vec![FIELD.into()],
        disabled: false,
        loading: false,
    };
    group_row(vec![
        text("Custom instructions", TextSize::Sm, UiTone::Default),
        row(vec![grow(input), save]),
    ])
}

fn item(action: &str, label: &str, payload: Value, active: bool) -> DropdownItem {
    DropdownItem {
        id: format!("title-{action}-{payload}"),
        label: label.into(),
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
        service: UI_SERVICE.into(),
        plugin_id: ID.into(),
        action_id: action.into(),
        payload,
        pin: None,
    }
}

fn dropdown(id: &str, items: Vec<DropdownItem>, placeholder: &str) -> UiNode {
    if items.is_empty() {
        return text("No models available", TextSize::Xs, UiTone::Muted);
    }
    let label = items
        .iter()
        .find(|i| i.active)
        .map_or(placeholder, |i| i.label.as_str())
        .to_owned();
    UiNode::Dropdown {
        id: id.into(),
        search_placeholder: (items.len() > 6).then(|| "Search models".into()),
        label,
        subtitle: None,
        icon: None,
        avatar: None,
        status_tone: None,
        variant: ButtonVariant::Secondary,
        trigger_style: Default::default(),
        placement: Default::default(),
        menu_animation: None,
        items,
        side_panel: None,
        header_action: None,
        rail_actions: vec![],
        on_open_action: None,
    }
}

fn setting(label: &str, note: &str, control: UiNode) -> UiNode {
    let copy = column(
        2,
        vec![
            text(label, TextSize::Sm, UiTone::Default),
            text(note, TextSize::Xs, UiTone::Muted),
        ],
    );
    let selector = UiNode::Box {
        style: NodeStyle {
            axis: Axis::Vertical,
            width: Some(232),
            ..Default::default()
        },
        children: vec![control],
    };
    group_row(vec![row(vec![grow(copy), selector])])
}

fn text(value: &str, size: TextSize, tone: UiTone) -> UiNode {
    UiNode::RichText {
        value: value.into(),
        size,
        tone,
        bold: size == TextSize::Sm,
        mono: false,
        truncate: false,
        color: None,
        size_px: (size == TextSize::Xl).then_some(28),
        weight: (size == TextSize::Xl).then_some(FontWeightSpec::Normal),
    }
}

fn grow(child: UiNode) -> UiNode {
    UiNode::Box {
        style: NodeStyle {
            flex_grow: Some(1),
            ..Default::default()
        },
        children: vec![child],
    }
}

fn column(gap: u16, children: Vec<UiNode>) -> UiNode {
    UiNode::Box {
        style: NodeStyle {
            axis: Axis::Vertical,
            gap: Some(gap),
            ..Default::default()
        },
        children,
    }
}

fn row(children: Vec<UiNode>) -> UiNode {
    UiNode::Box {
        style: NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            gap: Some(12),
            ..Default::default()
        },
        children,
    }
}

fn group_row(children: Vec<UiNode>) -> UiNode {
    UiNode::Box {
        style: NodeStyle {
            axis: Axis::Vertical,
            gap: Some(8),
            padding_x: Some(16),
            padding_y: Some(12),
            ..Default::default()
        },
        children,
    }
}
