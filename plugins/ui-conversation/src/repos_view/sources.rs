use nacho_contracts::ui::{
    Align, Axis, ButtonVariant, Justify, NodeStyle, SurfaceBg, TextSize, UiNode, UiTone,
};
use serde_json::json;

use crate::manifest::{ID, SERVICE};
use crate::nodes::{self, Action};

use super::{
    RepoAuthStateView, RepoAuthView, RepoSourceView, ReposState, empty_box, group_style, sync,
};

pub(super) fn updates_link() -> UiNode {
    let copy = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(2),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![
            nodes::bold("Automatic updates", TextSize::Sm, UiTone::Default),
            nodes::text(
                "Choose which plugins update automatically.",
                TextSize::Xs,
                UiTone::Muted,
            ),
        ],
    );
    let link = Action::new("repos-update-settings", "service.ui.shell", "set_view")
        .plugin_id("nacho.ui.shell")
        .icon("settings")
        .label("Settings → Updates & Advanced")
        .payload(json!({"view":"settings","tab":"system"}))
        .build();
    nodes::boxed(
        group_style(),
        vec![nodes::boxed(
            NodeStyle {
                axis: Axis::Horizontal,
                align: Some(Align::Center),
                justify: Some(Justify::Between),
                padding_x: Some(16),
                padding_y: Some(14),
                gap: Some(12),
                ..NodeStyle::default()
            },
            vec![copy, link],
        )],
    )
}

fn repo_input(field_id: &str, placeholder: &str, icon: &str, submit: Option<&str>) -> UiNode {
    nodes::boxed(
        NodeStyle {
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![UiNode::TextInput {
            field_id: field_id.to_owned(),
            placeholder: placeholder.to_owned(),
            value: String::new(),
            icon: Some(icon.to_owned()),
            shortcut_hint: None,
            masked: false,
            service: SERVICE.to_owned(),
            plugin_id: ID.to_owned(),
            submit_action: submit.map(str::to_owned),
        }],
    )
}

pub(super) fn add_repo_card(state: &ReposState) -> UiNode {
    UiNode::Collapsible {
        id: "add-source".into(),
        title: "Add repository".into(),
        icon: Some("plus".into()),
        tone: UiTone::Default,
        subtitle: None,
        trailing: None,
        default_open: false,
        live: false,
        children: vec![add_form(state)],
    }
}

fn add_form(state: &ReposState) -> UiNode {
    let url_input = repo_input("repo_add_url", "Repository URL", "globe", None);
    let fp_input = repo_input(
        "repo_add_fingerprint",
        "Key fingerprint (optional)",
        "shield-check",
        None,
    );
    let add = match &state.action_plugin {
        Some(owner) => Action::new(
            "repo-add-submit",
            nacho_contracts::services::PLUGIN_REPOS,
            "submit_repository",
        )
        .plugin_id(owner),
        None => Action::new("repo-add-submit", SERVICE, "add_plugin_repo"),
    }
    .icon("plus")
    .label("Add repository")
    .variant(ButtonVariant::Primary)
    .fields(&["repo_add_url", "repo_add_fingerprint"])
    .build();
    let mut rows = vec![
        url_input,
        fp_input,
        nodes::text(
            "Enter the Ed25519 fingerprint to check the signing key. Leave it blank to trust the first key you receive.",
            TextSize::Sm,
            UiTone::Muted,
        ),
    ];
    if let Some(message) = &state.add_error {
        rows.push(nodes::text(message, TextSize::Sm, UiTone::Danger));
    }
    rows.push(nodes::row(8, vec![add]));
    nodes::boxed(
        NodeStyle {
            gap: Some(12),
            padding_x: Some(16),
            padding_y: Some(16),
            ..group_style()
        },
        rows,
    )
}

pub(super) fn sources_card(state: &ReposState) -> UiNode {
    let sources = &state.sources;
    if sources.is_empty() {
        return empty_box("No repository sources configured.");
    }
    let mut rows = Vec::new();
    for (idx, src) in sources.iter().enumerate() {
        if idx > 0 {
            rows.push(UiNode::Divider);
        }
        rows.push(source_row(src, state));
    }
    nodes::boxed(group_style(), rows)
}

fn source_controls(src: &RepoSourceView, state: &ReposState) -> UiNode {
    nodes::row(
        8,
        vec![
            sync::button(state, Some(src)),
            UiNode::ToggleSwitch {
                id: format!("repo-toggle-{}", src.id),
                label: None,
                checked: src.enabled,
                service: SERVICE.to_owned(),
                plugin_id: ID.to_owned(),
                action_id: "toggle_plugin_repo".to_owned(),
                payload: json!({ "repo_id": &src.id }),
            },
            Action::new(
                &format!("repo-remove-{}", src.id),
                SERVICE,
                "remove_plugin_repo",
            )
            .icon("trash")
            .tooltip("Remove repository")
            .variant(ButtonVariant::Icon)
            .payload(json!({ "repo_id": &src.id }))
            .build(),
        ],
    )
}

fn source_auth_badge(src: &RepoSourceView) -> Option<UiNode> {
    match &src.auth_state {
        RepoAuthStateView::SignedIn { identity, .. } => {
            let label = match identity.as_deref().filter(|s| !s.is_empty()) {
                Some(id) => format!("Signed in · {id}"),
                None => "Signed in".to_owned(),
            };
            Some(nodes::badge(label, UiTone::Success))
        }
        RepoAuthStateView::PendingDevice { .. } => {
            Some(nodes::badge("Waiting for approval", UiTone::Warning))
        }
        RepoAuthStateView::SignedOut
            if src.auth.as_ref().is_some_and(|a| !a.methods.is_empty()) =>
        {
            Some(nodes::badge("Sign in required", UiTone::Accent))
        }
        _ => None,
    }
}

fn source_auth_section(src: &RepoSourceView) -> Option<UiNode> {
    match &src.auth_state {
        RepoAuthStateView::SignedIn { method_label, .. } => {
            let detail = if method_label.is_empty() {
                "Authenticated session active".to_owned()
            } else {
                format!("Authenticated via {method_label}")
            };
            Some(nodes::row(
                8,
                vec![
                    nodes::text(detail, TextSize::Xs, UiTone::Muted),
                    Action::new(
                        &format!("repo-sign-out-{}", src.id),
                        SERVICE,
                        "sign_out_plugin_repo",
                    )
                    .icon("log-out")
                    .label("Sign out")
                    .variant(ButtonVariant::Ghost)
                    .payload(json!({ "repo_id": &src.id }))
                    .build(),
                ],
            ))
        }
        RepoAuthStateView::PendingDevice {
            user_code,
            verification_uri,
            verification_uri_complete,
        } => Some(pending_device_box(
            &src.id,
            user_code,
            verification_uri_complete
                .as_deref()
                .unwrap_or(verification_uri),
        )),
        RepoAuthStateView::SignedOut => src
            .auth
            .as_ref()
            .and_then(|cfg| sign_in_methods_box(&src.id, cfg)),
        RepoAuthStateView::None => None,
    }
}

fn device_controls(repo_id: &str, open_url: &str) -> UiNode {
    nodes::row(
        8,
        vec![
            Action::new(
                &format!("repo-poll-auth-{repo_id}"),
                SERVICE,
                "poll_plugin_repo_auth",
            )
            .icon("check")
            .label("Complete sign-in")
            .variant(ButtonVariant::Primary)
            .payload(json!({ "repo_id": repo_id }))
            .build(),
            Action::new(
                &format!("repo-open-auth-{repo_id}"),
                SERVICE,
                "open_repo_auth_url",
            )
            .icon("external-link")
            .label("Open browser")
            .variant(ButtonVariant::Secondary)
            .payload(json!({ "url": open_url }))
            .build(),
            Action::new(
                &format!("repo-cancel-auth-{repo_id}"),
                SERVICE,
                "cancel_plugin_repo_auth",
            )
            .label("Cancel")
            .variant(ButtonVariant::Ghost)
            .payload(json!({ "repo_id": repo_id }))
            .build(),
        ],
    )
}

fn pending_device_box(repo_id: &str, user_code: &str, open_url: &str) -> UiNode {
    let actions = device_controls(repo_id, open_url);
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(8),
            padding_x: Some(12),
            padding_y: Some(10),
            radius: Some(8),
            bg: Some(SurfaceBg::Hover),
            ..NodeStyle::default()
        },
        vec![
            nodes::text(
                "Enter this verification code in your browser, then click Complete sign-in:",
                TextSize::Xs,
                UiTone::Muted,
            ),
            UiNode::RichText {
                value: user_code.to_owned(),
                size: TextSize::Lg,
                tone: UiTone::Default,
                bold: true,
                mono: true,
                truncate: false,
                color: None,
                size_px: None,
                weight: None,
            },
            actions,
        ],
    )
}

fn sign_in_methods_box(repo_id: &str, cfg: &RepoAuthView) -> Option<UiNode> {
    if cfg.methods.is_empty() {
        return None;
    }
    let buttons: Vec<UiNode> = cfg
        .methods
        .iter()
        .enumerate()
        .map(|(idx, method)| {
            let variant = if idx == 0 {
                ButtonVariant::Primary
            } else {
                ButtonVariant::Secondary
            };
            Action::new(
                &format!("repo-auth-{repo_id}-{idx}"),
                SERVICE,
                "start_plugin_repo_auth",
            )
            .icon(method.icon.as_deref().unwrap_or("log-in"))
            .label(&method.label)
            .variant(variant)
            .payload(json!({ "repo_id": repo_id, "method_index": idx }))
            .build()
        })
        .collect();
    let mut children = vec![nodes::row(8, buttons)];
    if let Some(consent) = auth_consent_summary(cfg) {
        children.push(nodes::text(consent, TextSize::Xs, UiTone::Muted));
    }
    Some(nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(6),
            ..NodeStyle::default()
        },
        children,
    ))
}

fn auth_consent_summary(cfg: &RepoAuthView) -> Option<String> {
    let mut parts = Vec::new();
    if !cfg.allowed_hosts.is_empty() {
        parts.push(format!("Hosts: {}", cfg.allowed_hosts.join(", ")));
    }
    let scopes: Vec<&str> = cfg
        .methods
        .iter()
        .flat_map(|m| m.scopes.iter().map(String::as_str))
        .collect();
    if !scopes.is_empty() {
        parts.push(format!("Scopes: {}", scopes.join(", ")));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

fn source_row_title(src: &RepoSourceView, syncing: bool) -> UiNode {
    let (label, tone) = if !src.enabled {
        ("Disabled", UiTone::Muted)
    } else if syncing {
        ("Syncing…", UiTone::Accent)
    } else if src.last_error.is_some() {
        ("Sync failed", UiTone::Danger)
    } else if src.last_synced_at.is_some() && src.fingerprint.trim().is_empty() {
        ("Unsigned", UiTone::Warning)
    } else if src.last_synced_at.is_some() {
        ("Verified", UiTone::Success)
    } else {
        ("Never synced", UiTone::Muted)
    };
    let mut items = vec![
        nodes::icon("globe", 16, UiTone::Muted),
        nodes::bold(&src.name, TextSize::Base, UiTone::Default),
        nodes::badge(label, tone),
    ];
    if let Some(badge) = source_auth_badge(src) {
        items.push(badge);
    }
    nodes::row(8, items)
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn elapsed_seconds(timestamp: u64) -> Option<u64> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs()
        .checked_sub(timestamp)
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn elapsed_seconds(_: u64) -> Option<u64> {
    None
}

fn last_sync(src: &RepoSourceView) -> String {
    let signed = !src.fingerprint.trim().is_empty();
    let Some(timestamp) = src.verified_at_secs else {
        return if src.last_synced_at.is_some() {
            if signed {
                "Verified index · Last sync time unknown".into()
            } else {
                "Unsigned repo · Last sync time unknown".into()
            }
        } else if signed {
            "Signature not checked yet".into()
        } else {
            "Not synced yet".into()
        };
    };
    let age = elapsed_seconds(timestamp);
    let when = match age {
        None => "time unknown".into(),
        Some(0..60) => "just now".into(),
        Some(seconds @ 60..3600) => format!("{} min ago", seconds / 60),
        Some(seconds @ 3600..86400) => format!("{} h ago", seconds / 3600),
        Some(seconds) => format!("{} d ago", seconds / 86400),
    };
    let unit = if src.plugin_count == 1 {
        "plugin"
    } else {
        "plugins"
    };
    let trust = if signed {
        "Signature verified"
    } else {
        "Unsigned repo"
    };
    format!(
        "Last successful sync {when} · {trust} · {} {unit}",
        src.plugin_count
    )
}

fn source_row(src: &RepoSourceView, state: &ReposState) -> UiNode {
    let syncing = state.syncing.contains(&src.id);
    let mut lines = vec![
        source_row_title(src, syncing),
        nodes::text(last_sync(src), TextSize::Sm, UiTone::Default),
    ];
    if !syncing && let Some(err) = src.last_error.as_deref() {
        lines.push(nodes::text(err, TextSize::Sm, UiTone::Danger));
    }
    if let Some(auth_ui) = source_auth_section(src) {
        lines.push(auth_ui);
    }
    lines.push(source_controls(src, state));
    let mut info = vec![nodes::text(&src.url, TextSize::Sm, UiTone::Muted)];
    if !src.owner.is_empty() {
        info.push(nodes::text(&src.owner, TextSize::Sm, UiTone::Muted));
    }
    if !src.fingerprint.is_empty() {
        info.push(UiNode::SelectableText {
            id: format!("repo-key-{}", src.id),
            value: format!("Ed25519 · {}", src.fingerprint),
            size: TextSize::Sm,
            tone: UiTone::Default,
        });
    }
    lines.push(UiNode::Collapsible {
        id: format!("repo-trust-{}", src.id),
        title: "Source and signing key".into(),
        icon: Some("shield-check".into()),
        subtitle: None,
        trailing: None,
        tone: UiTone::Muted,
        default_open: false,
        live: false,
        children: info,
    });
    nodes::boxed(
        NodeStyle {
            gap: Some(12),
            padding_x: Some(16),
            padding_y: Some(16),
            ..Default::default()
        },
        lines,
    )
}
