use nacho_contracts::app_update::AvailableUpdate;
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, FontWeightSpec, Justify, NodeStyle, SurfaceBg,
    TextSize, UiNode, UiTone,
};
use serde_json::Value;

use crate::manifest::{ID, UI_SERVICE};
use crate::state::UpdaterState;

pub(crate) fn render_status_banner(update: &AvailableUpdate, has_pubkey: bool) -> UiNode {
    let mut actions = Vec::new();
    if has_pubkey {
        actions.push(btn(
            "app-updater-banner-install",
            "Update & Restart",
            "download",
            ButtonVariant::Primary,
            "install_update",
        ));
    }
    actions.push(btn(
        "app-updater-banner-dismiss",
        "Dismiss",
        "x",
        ButtonVariant::Ghost,
        "dismiss_banner",
    ));
    UiNode::Box {
        style: NodeStyle {
            axis: Axis::Horizontal,
            justify: Some(Justify::Between),
            align: Some(Align::Center),
            gap: Some(10),
            padding_x: Some(14),
            padding_y: Some(6),
            bg: Some(SurfaceBg::Panel),
            border: Some(BorderSide::Top),
            ..NodeStyle::default()
        },
        children: vec![
            UiNode::Row {
                gap: 8,
                children: vec![
                    UiNode::Badge {
                        label: format!("v{}", update.version),
                        tone: UiTone::Accent,
                    },
                    UiNode::Text {
                        value: format!(
                            "Nacho v{} is available (current: v{}).",
                            update.version, update.current_version
                        ),
                        tone: UiTone::Default,
                        bold: false,
                    },
                ],
            },
            UiNode::Row {
                gap: 6,
                children: actions,
            },
        ],
    }
}

pub(crate) fn render_settings_page(st: &UpdaterState) -> UiNode {
    let mut children = vec![
        render_header(),
        render_status_card(st),
        render_config_card(st),
    ];
    if let Some(upd) = &st.available
        && let Some(notes) = upd
            .notes
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        children.push(render_notes_card(&upd.version, notes));
    }
    UiNode::Box {
        style: NodeStyle {
            axis: Axis::Vertical,
            gap: Some(16),
            padding_x: Some(24),
            padding_y: Some(20),
            ..NodeStyle::default()
        },
        children,
    }
}

fn render_header() -> UiNode {
    UiNode::Column {
        gap: 4,
        children: vec![
            UiNode::RichText {
                value: "App Updates".to_owned(),
                size: TextSize::Lg,
                tone: UiTone::Default,
                bold: true,
                mono: false,
                truncate: false,
                color: None,
                size_px: None,
                weight: Some(FontWeightSpec::Semibold),
            },
            UiNode::Text {
                value: "Check for signed Nacho desktop releases and install updates in-app."
                    .to_owned(),
                tone: UiTone::Muted,
                bold: false,
            },
        ],
    }
}

fn status_env_summary(st: &UpdaterState) -> (String, String, bool, Option<String>) {
    match &st.last_env {
        Some(env) => {
            let target = env.target.as_deref().unwrap_or("unknown");
            (
                format!("v{} ({target})", env.current_version),
                env.install_kind.label().to_owned(),
                env.self_update_supported,
                env.managed_hint.clone(),
            )
        }
        None => (
            "Remote / Web runtime".to_owned(),
            "Not applicable".to_owned(),
            false,
            Some(
                "Desktop app updates are only available when running the local desktop app."
                    .to_owned(),
            ),
        ),
    }
}

fn render_status_card(st: &UpdaterState) -> UiNode {
    let (version_label, install_label, can_install, managed_hint) = status_env_summary(st);
    let mut rows = vec![UiNode::Row {
        gap: 8,
        children: vec![
            UiNode::Text {
                value: format!("Current version: {version_label}"),
                tone: UiTone::Default,
                bold: true,
            },
            UiNode::Badge {
                label: install_label,
                tone: UiTone::Muted,
            },
        ],
    }];
    if let Some(hint) = managed_hint {
        rows.push(text_line(hint, UiTone::Muted));
    }
    if let Some(msg) = &st.status_message {
        rows.push(text_line(msg.clone(), UiTone::Success));
    }
    if let Some(err) = &st.last_error {
        rows.push(text_line(err.clone(), UiTone::Danger));
    }
    rows.push(render_status_actions(st, can_install));
    card(rows)
}

fn text_line(value: String, tone: UiTone) -> UiNode {
    UiNode::Text {
        value,
        tone,
        bold: false,
    }
}

fn render_status_actions(st: &UpdaterState, can_install: bool) -> UiNode {
    let mut buttons = vec![btn(
        "app-updater-check",
        "Check for updates",
        "refresh-cw",
        ButtonVariant::Secondary,
        "check_updates",
    )];
    if let Some(upd) = &st.available
        && can_install
        && !st.effective_pubkey().is_empty()
    {
        let label = format!("Install v{} & Restart", upd.version);
        buttons.push(btn(
            "app-updater-install",
            &label,
            "download",
            ButtonVariant::Primary,
            "install_update",
        ));
    }
    buttons.push(UiNode::ToggleSwitch {
        id: "app-updater-toggle-auto".to_owned(),
        label: Some("Auto-check on launch".to_owned()),
        checked: st.auto_check,
        service: UI_SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "toggle_auto_check".to_owned(),
        payload: Value::Null,
    });
    UiNode::Row {
        gap: 8,
        children: buttons,
    }
}

fn render_config_card(st: &UpdaterState) -> UiNode {
    let fields = vec![
        "app_updater_feed_url".to_owned(),
        "app_updater_pubkey".to_owned(),
    ];
    card(vec![
        UiNode::Text {
            value: "Release Feed".to_owned(),
            tone: UiTone::Default,
            bold: true,
        },
        text_line("Manifest URL (latest.json)".to_owned(), UiTone::Muted),
        input_field(
            "app_updater_feed_url",
            "https://github.com/OlaHulleberg/nacho/releases/download/desktop-latest/latest.json",
            st.effective_feed_url(),
        ),
        text_line(
            "Minisign Public Key (optional override)".to_owned(),
            UiTone::Muted,
        ),
        input_field(
            "app_updater_pubkey",
            "Uses bundled release public key when empty",
            st.pubkey.clone(),
        ),
        UiNode::Row {
            gap: 8,
            children: vec![
                btn_fields(
                    "app-updater-save-config",
                    "Save feed",
                    "check",
                    "save_config",
                    fields,
                ),
                btn(
                    "app-updater-reset-feed",
                    "Reset default",
                    "rotate-ccw",
                    ButtonVariant::Ghost,
                    "reset_feed",
                ),
            ],
        },
    ])
}

fn input_field(field_id: &str, placeholder: &str, value: String) -> UiNode {
    UiNode::TextInput {
        field_id: field_id.to_owned(),
        placeholder: placeholder.to_owned(),
        value,
        icon: None,
        shortcut_hint: None,
        masked: false,
        service: UI_SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        submit_action: Some("save_config".to_owned()),
    }
}

fn render_notes_card(version: &str, notes: &str) -> UiNode {
    card(vec![
        UiNode::Text {
            value: format!("Release Notes — v{version}"),
            tone: UiTone::Default,
            bold: true,
        },
        UiNode::Markdown {
            id: format!("app-updater-notes-{version}"),
            content: notes.to_owned(),
            stream_smooth: false,
        },
    ])
}

fn card(children: Vec<UiNode>) -> UiNode {
    UiNode::Box {
        style: NodeStyle {
            axis: Axis::Vertical,
            gap: Some(10),
            padding_x: Some(16),
            padding_y: Some(14),
            radius: Some(10),
            bg: Some(SurfaceBg::Card),
            border: Some(BorderSide::All),
            ..NodeStyle::default()
        },
        children,
    }
}

fn btn(id: &str, label: &str, icon: &str, variant: ButtonVariant, action_id: &str) -> UiNode {
    UiNode::ActionButton {
        id: id.to_owned(),
        label: Some(label.to_owned()),
        icon: Some(icon.to_owned()),
        tooltip: None,
        variant,
        service: UI_SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: action_id.to_owned(),
        payload: Value::Null,
        field_ids: Vec::new(),
        disabled: false,
        loading: false,
    }
}

fn btn_fields(
    id: &str,
    label: &str,
    icon: &str,
    action_id: &str,
    field_ids: Vec<String>,
) -> UiNode {
    UiNode::ActionButton {
        id: id.to_owned(),
        label: Some(label.to_owned()),
        icon: Some(icon.to_owned()),
        tooltip: None,
        variant: ButtonVariant::Secondary,
        service: UI_SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: action_id.to_owned(),
        payload: Value::Null,
        field_ids,
        disabled: false,
        loading: false,
    }
}
