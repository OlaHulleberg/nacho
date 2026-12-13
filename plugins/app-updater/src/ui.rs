mod managed;
pub(crate) mod strip;
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, NodeStyle, SurfaceBg, TextSize, UiNode, UiTone,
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

pub(crate) struct Page<'a> {
    pub st: &'a UpdaterState,
    pub entries: &'a [crate::managed::Entry],
    pub setup: Option<&'a str>,
    pub guard: Option<&'a str>,
    pub live: &'a crate::live::View,
    pub catalog: &'a crate::inventory::Catalog,
}

pub(crate) fn render_settings_page(page: Page<'_>) -> UiNode {
    let st = page.st;
    let mut children = vec![header(&page), card(vec![policy(st), desktop(&page)])];
    if !page.entries.is_empty() {
        children.push(managed::section(&page));
    }
    if !page.catalog.catalog.is_empty() {
        children.push(managed::plugins(&page));
    }
    children.push(history(st));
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
    UiNode::Column { gap: 16, children }
}

fn elapsed(at: u64) -> String {
    let mins = crate::state::now().saturating_sub(at) / 60;
    match mins {
        0 => "just now".into(),
        1..60 => format!("{mins} min ago"),
        60..1440 => format!("{} hr ago", mins / 60),
        _ => format!("{} d ago", mins / 1440),
    }
}

fn line(children: Vec<UiNode>, divider: bool) -> UiNode {
    boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            gap: Some(10),
            padding_y: Some(6),
            border: divider.then_some(BorderSide::Bottom),
            ..Default::default()
        },
        children,
    )
}

fn copy(title: &str, subtitle: &str) -> UiNode {
    boxed(
        NodeStyle {
            axis: Axis::Vertical,
            flex_grow: Some(1),
            gap: Some(3),
            ..Default::default()
        },
        vec![
            rich_text(title, TextSize::Base, UiTone::Default, true),
            rich_text(subtitle, TextSize::Xs, UiTone::Muted, false),
        ],
    )
}

fn header(page: &Page) -> UiNode {
    let mut last = page.st.last_checked.map_or_else(
        || "No checks yet".into(),
        |at| format!("Last checked {}", elapsed(at)),
    );
    let available = usize::from(page.st.available.is_some())
        + page
            .entries
            .iter()
            .filter(|entry| {
                entry.item.status == nacho_contracts::managed_updates::UpdateStatus::Available
            })
            .count()
        + page
            .catalog
            .catalog
            .iter()
            .filter(|p| p.status == "update_available")
            .count();
    if available > 0 {
        last.push_str(&format!("  ·  {available} available"));
    }
    let text = page.live.progress.as_deref().unwrap_or(&last);
    let mut children = vec![boxed(
        NodeStyle {
            flex_grow: Some(1),
            gap: Some(4),
            ..Default::default()
        },
        vec![
            rich_text("Updates", TextSize::Lg, UiTone::Default, true),
            rich_text(text, TextSize::Sm, UiTone::Muted, false),
        ],
    )];
    if page.live.progress.is_some() {
        children.push(UiNode::Spinner {
            label: None,
            size: Some(16),
        });
    } else {
        children.push(btn(
            "app-updater-check",
            "Check now",
            "refresh-cw",
            ButtonVariant::Secondary,
            "check_updates",
        ));
    }
    line(children, false)
}

fn switch(key: Option<&str>, checked: bool) -> UiNode {
    UiNode::ToggleSwitch {
        id: format!("app-updater-auto-{}", key.unwrap_or("all")),
        label: key.map(|_| "Auto".into()),
        checked,
        service: UI_SERVICE.into(),
        plugin_id: ID.into(),
        action_id: "set_auto_update".into(),
        payload: serde_json::json!({"key":key}),
    }
}

fn policy(st: &UpdaterState) -> UiNode {
    let detail = if st.auto_update {
        "Update plugins and tools when idle. You choose when to restart."
    } else {
        "Automatic updates are paused. Your individual choices are saved."
    };
    line(
        vec![
            copy("Automatic updates", detail),
            switch(None, st.auto_update),
        ],
        true,
    )
}

fn desktop(page: &Page) -> UiNode {
    let st = page.st;
    let Some(env) = &st.last_env else {
        return copy(
            "Desktop app",
            "Check for desktop releases in the local app.",
        );
    };
    let title = format!("Desktop app  ·  v{}", env.current_version);
    let status = if let Some(update) = &st.available {
        format!("v{} is available", update.version)
    } else if page.live.desktop_error.is_none()
        && st.last_checked.is_some()
        && env.self_update_supported
    {
        "Up to date".into()
    } else {
        env.install_kind.label().into()
    };
    let mut content = vec![copy(&title, &status)];
    if let Some(update) = st.installable_update() {
        content.push(strip::install(update, "app-updater-install", false));
    }
    let mut rows = vec![line(content, false)];
    if let Some(hint) = &env.managed_hint {
        rows.push(rich_text(hint, TextSize::Xs, UiTone::Muted, false));
    }
    if let Some(msg) = page.guard {
        rows.push(rich_text(msg, TextSize::Sm, UiTone::Warning, false));
    }
    if let Some(err) = &page.live.desktop_error {
        rows.push(rich_text(err, TextSize::Sm, UiTone::Danger, false));
    }
    UiNode::Column {
        gap: 4,
        children: rows,
    }
}

fn history(st: &UpdaterState) -> UiNode {
    let children = st
        .history
        .iter()
        .map(|h| {
            let kind = if h.background { "Automatic" } else { "Manual" };
            let detail = if h.version.is_empty() {
                kind.into()
            } else {
                format!("v{}  ·  {kind}", h.version)
            };
            line(
                vec![
                    copy(&h.label, &detail),
                    rich_text(&elapsed(h.at), TextSize::Xs, UiTone::Muted, false),
                ],
                false,
            )
        })
        .collect();
    UiNode::Collapsible {
        id: "app-updater-history".into(),
        title: "Recently updated".into(),
        subtitle: Some(st.history.first().map_or_else(
            || "No updates installed yet".into(),
            |h| format!("{}  ·  {}", h.label, elapsed(h.at)),
        )),
        trailing: None,
        icon: None,
        tone: UiTone::Default,
        default_open: false,
        live: false,
        children,
    }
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
            gap: Some(4),
            padding_x: Some(16),
            padding_y: Some(8),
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
