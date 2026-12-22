use nacho_contracts::services::VOICE;
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, DropdownItem, FontFamily, FontWeightSpec, Justify,
    NodeStyle, SurfaceBg, TextSize, UiNode, UiSurface, UiTone,
};
use nacho_contracts::voice::VoiceMode;
use serde_json::{Value, json};

use crate::{ID, SURFACE, model};

pub fn surface(mode: VoiceMode, label: Option<&str>, available: bool) -> UiSurface {
    let title = UiNode::Box {
        style: NodeStyle {
            font_family: Some(FontFamily::Serif),
            ..Default::default()
        },
        children: vec![text("Voice", TextSize::Xl, UiTone::Default)],
    };
    let group = UiNode::Box {
        style: NodeStyle {
            axis: Axis::Vertical,
            radius: Some(10),
            bg: Some(SurfaceBg::Card),
            border: Some(BorderSide::All),
            ..Default::default()
        },
        children: vec![
            mode_row(mode, label, available),
            UiNode::Divider,
            model_row(),
        ],
    };
    UiSurface {
        id: SURFACE.into(),
        plugin_id: ID.into(),
        service: VOICE.into(),
        priority: 100,
        root: column(16, vec![title, group]),
    }
}

fn mode_row(mode: VoiceMode, label: Option<&str>, available: bool) -> UiNode {
    let mut options = vec![
        (VoiceMode::Auto, "Auto"),
        (VoiceMode::Local, "Local transcription"),
    ];
    if let Some(label) = label {
        options.push((VoiceMode::Interactive, label));
    } else if mode == VoiceMode::Interactive {
        options.push((mode, "App unavailable"));
    }
    let items = options
        .into_iter()
        .map(|(value, label)| item("set_mode", label, json!(value), value == mode))
        .collect();
    let note = match mode {
        VoiceMode::Auto => {
            "Attach audio for models that accept it. Otherwise, dictate text locally."
        }
        VoiceMode::Local => {
            "Always turn speech into editable text on this device. Audio stays local."
        }
        VoiceMode::Interactive if !available => {
            "Install and enable the dictation app on this device, or choose another mode."
        }
        VoiceMode::Interactive => {
            "Use the selected app’s microphone and transcription settings. Enable automatic pasting into the composer."
        }
    };
    setting("Voice input", note, dropdown("voice-mode", items, "Auto"))
}

fn model_row() -> UiNode {
    let ready = model::installed();
    let note = if ready {
        "Multilingual · 59.7 MB · Works offline"
    } else {
        "Multilingual · 59.7 MB · Downloads once on first local dictation"
    };
    let copy = column(
        2,
        vec![
            text("Whisper Base", TextSize::Sm, UiTone::Default),
            text(note, TextSize::Xs, UiTone::Muted),
        ],
    );
    let status = if ready { "Installed" } else { "Not downloaded" };
    group_row(vec![row(vec![
        grow(copy),
        text(status, TextSize::Xs, UiTone::Muted),
    ])])
}

fn item(action: &str, label: &str, payload: Value, active: bool) -> DropdownItem {
    DropdownItem {
        id: format!("voice-{action}-{payload}"),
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
        service: VOICE.into(),
        plugin_id: ID.into(),
        action_id: action.into(),
        payload,
        pin: None,
    }
}

fn dropdown(id: &str, items: Vec<DropdownItem>, placeholder: &str) -> UiNode {
    if items.is_empty() {
        return text("No modes available", TextSize::Xs, UiTone::Muted);
    }
    let label = items
        .iter()
        .find(|i| i.active)
        .map_or(placeholder, |i| i.label.as_str())
        .to_owned();
    UiNode::Dropdown {
        id: id.into(),
        search_placeholder: None,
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
            width: Some(194),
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
