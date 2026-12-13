pub(crate) mod managed;
pub(crate) mod strip;
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, FontWeightSpec, NodeStyle, SurfaceBg, TextSize, UiNode,
    UiTone,
};
use serde_json::Value;

use crate::manifest::{DEFAULT_FEED_URL, ID, UI_SERVICE, UI_SHELL_SERVICE};
use crate::state::UpdaterState;

fn settings_link(id: String, tab: &str, label: &str, icon: &str, tooltip: &str) -> UiNode {
    UiNode::ActionButton {
        id,
        label: Some(label.into()),
        icon: Some(icon.into()),
        tooltip: Some(tooltip.into()),
        variant: ButtonVariant::Secondary,
        service: UI_SHELL_SERVICE.into(),
        plugin_id: "nacho.ui.shell".into(),
        action_id: "set_view".into(),
        payload: serde_json::json!({"view":"settings","tab":tab}),
        field_ids: vec![],
        disabled: false,
        loading: false,
    }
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
    setup: Option<&str>,
    notice: Option<&nacho_contracts::managed_updates::ManagedUpdateNotice>,
) -> UiNode {
    let mut children = vec![render_header(), render_status_card(st)];
    if !entries.is_empty() || notice.is_some() {
        children.push(managed::section(entries, setup, notice));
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
                value: "Check for signed releases of the Nacho desktop app.".to_owned(),
                tone: UiTone::Muted,
                bold: false,
            },
        ],
    }
}

fn render_status_card(st: &UpdaterState) -> UiNode {
    let Some(env) = &st.last_env else {
        return card(vec![text_line(
            "Check for updates in the local desktop app.".into(),
            UiTone::Muted,
        )]);
    };
    let mut rows = vec![version_row(env)];
    if let Some(hint) = &env.managed_hint {
        rows.push(text_line(hint.clone(), UiTone::Muted));
    }
    if let Some(err) = &st.last_error {
        rows.push(text_line(err.clone(), UiTone::Danger));
    } else if let Some(msg) = &st.status_message {
        rows.push(text_line(msg.clone(), UiTone::Success));
    }
    if let Some(update) = st.installable_update() {
        rows.push(UiNode::Row {
            gap: 0,
            children: vec![strip::install(update, "app-updater-install", false)],
        });
    }
    if env.self_update_supported {
        rows.push(UiNode::ToggleSwitch {
            id: "app-updater-toggle-auto".to_owned(),
            label: Some("Auto-check on launch".to_owned()),
            checked: st.auto_check,
            service: UI_SERVICE.to_owned(),
            plugin_id: ID.to_owned(),
            action_id: "toggle_auto_check".to_owned(),
            payload: Value::Null,
        });
    }
    card(rows)
}

fn version_row(env: &nacho_contracts::app_update::AppEnvironment) -> UiNode {
    let mut platform = env.install_kind.label().to_owned();
    if let Some(target) = &env.target {
        platform.push_str(&format!(" · {target}"));
    }
    let version = format!("Nacho v{}", env.current_version);
    let details = boxed(
        NodeStyle {
            flex_grow: Some(1),
            gap: Some(4),
            ..Default::default()
        },
        vec![
            rich_text(&version, TextSize::Base, UiTone::Default, true),
            rich_text(&platform, TextSize::Xs, UiTone::Muted, false),
        ],
    );
    boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            gap: Some(8),
            align: Some(Align::Center),
            ..Default::default()
        },
        vec![
            details,
            btn(
                "app-updater-check",
                "Check for updates",
                "refresh-cw",
                ButtonVariant::Secondary,
                "check_updates",
            ),
        ],
    )
}

fn text_line(value: String, tone: UiTone) -> UiNode {
    UiNode::Text {
        value,
        tone,
        bold: false,
    }
}

fn render_config_card(st: &UpdaterState) -> UiNode {
    let fields = vec![
        "app_updater_feed_url".to_owned(),
        "app_updater_pubkey".to_owned(),
    ];
    let overrides = st.effective_feed_url() != DEFAULT_FEED_URL
        || st.effective_pubkey() != crate::manifest::default_pubkey().trim();
    UiNode::Collapsible {
        id: "app-updater-advanced".into(),
        title: "Advanced".into(),
        subtitle: Some(
            if overrides {
                "Custom release settings"
            } else {
                "Release feed and signing key"
            }
            .into(),
        ),
        trailing: None,
        icon: None,
        tone: UiTone::Default,
        default_open: false,
        live: false,
        children: vec![
            text_line("Release feed URL (latest.json)".to_owned(), UiTone::Muted),
            input_field(
                "app_updater_feed_url",
                DEFAULT_FEED_URL,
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
                        "Reset feed URL",
                        "rotate-ccw",
                        ButtonVariant::Ghost,
                        "reset_feed",
                    ),
                ],
            },
        ],
    }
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
