pub(crate) mod managed;
use nacho_contracts::app_update::AvailableUpdate;
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, FontWeightSpec, Justify, NodeStyle, SurfaceBg,
    TextSize, UiNode, UiTone,
};
use serde_json::Value;

use crate::manifest::{ID, UI_SERVICE};
use crate::state::UpdaterState;

pub(crate) fn render_sidebar_strip(update: &AvailableUpdate, has_pubkey: bool) -> UiNode {
    let top_row = sidebar_top_row();
    let bottom_row = sidebar_bottom_row(update, has_pubkey);
    boxed(
        NodeStyle {
            axis: Axis::Vertical,
            padding_x: Some(8),
            padding_y: Some(6),
            ..NodeStyle::default()
        },
        vec![boxed(
            NodeStyle {
                axis: Axis::Vertical,
                gap: Some(6),
                padding_x: Some(10),
                padding_y: Some(8),
                bg: Some(SurfaceBg::Card),
                border: Some(BorderSide::All),
                radius: Some(8),
                ..NodeStyle::default()
            },
            vec![top_row, bottom_row],
        )],
    )
}

fn sidebar_top_row() -> UiNode {
    let dismiss = UiNode::ActionButton {
        id: "app-updater-sidebar-dismiss".to_owned(),
        label: None,
        icon: Some("x".to_owned()),
        tooltip: Some("Dismiss".to_owned()),
        variant: ButtonVariant::Ghost,
        service: UI_SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "dismiss_banner".to_owned(),
        payload: Value::Null,
        field_ids: Vec::new(),
        disabled: false,
        loading: false,
    };
    let top_left = boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            gap: Some(6),
            align: Some(Align::Center),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![
            UiNode::StatusDot {
                tone: UiTone::Accent,
                size: Some(6),
            },
            rich_text("Nacho update", TextSize::Xs, UiTone::Default, true),
        ],
    );
    boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            gap: Some(4),
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            ..NodeStyle::default()
        },
        vec![top_left, dismiss],
    )
}

fn sidebar_bottom_row(update: &AvailableUpdate, has_pubkey: bool) -> UiNode {
    let subtitle = format!("v{} → v{}", update.current_version, update.version);
    let mut bottom_children = vec![boxed(
        NodeStyle {
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![rich_text(&subtitle, TextSize::Xs, UiTone::Muted, false)],
    )];
    if has_pubkey {
        bottom_children.push(btn(
            "app-updater-sidebar-install",
            "Update",
            "download",
            ButtonVariant::Primary,
            "install_update",
        ));
    }
    boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            gap: Some(8),
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            ..NodeStyle::default()
        },
        bottom_children,
    )
}

pub(crate) fn render_compact_strip(update: &AvailableUpdate, has_pubkey: bool) -> UiNode {
    let tooltip = format!(
        "Update Nacho (v{} → v{})",
        update.current_version, update.version
    );
    let inner = if has_pubkey {
        UiNode::ActionButton {
            id: "app-updater-rail-install".to_owned(),
            label: None,
            icon: Some("download".to_owned()),
            tooltip: Some(tooltip),
            variant: ButtonVariant::Icon,
            service: UI_SERVICE.to_owned(),
            plugin_id: ID.to_owned(),
            action_id: "install_update".to_owned(),
            payload: Value::Null,
            field_ids: Vec::new(),
            disabled: false,
            loading: false,
        }
    } else {
        UiNode::Icon {
            name: "download".to_owned(),
            size: Some(15),
            tone: UiTone::Accent,
            color: None,
        }
    };
    boxed(
        NodeStyle {
            axis: Axis::Vertical,
            padding_y: Some(4),
            align: Some(Align::Center),
            ..NodeStyle::default()
        },
        vec![inner],
    )
}

fn boxed(style: NodeStyle, children: Vec<UiNode>) -> UiNode {
    UiNode::Box { style, children }
}

fn rich_text(value: &str, size: TextSize, tone: UiTone, bold: bool) -> UiNode {
    UiNode::RichText {
        value: value.to_owned(),
        size,
        tone,
        bold,
        mono: false,
        truncate: false,
        color: None,
        size_px: None,
        weight: None,
    }
}

pub(crate) fn render_settings_page(
    st: &UpdaterState,
    entries: &[crate::managed::Entry],
    notice: Option<&nacho_contracts::managed_updates::ManagedUpdateNotice>,
) -> UiNode {
    let mut children = vec![render_header(), render_status_card(st)];
    if let Some(notice) = notice {
        children.push(managed::notice(notice, false));
    }
    if !entries.is_empty() {
        children.push(managed::section(entries));
    }
    children.push(render_config_card(st));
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
