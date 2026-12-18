use nacho_contracts::ui::{DropdownItem, DropdownTriggerStyle, MenuDivider, MenuPlacement};

use super::*;

pub(super) fn unavailable() -> UiNode {
    section(vec![identity(
        "triangle-alert",
        "GitHub settings are unavailable",
        "Check your connection and try again.",
        cloud_action_button("github-retry", "Retry", "cloud_retry", json!({})),
    )])
}

fn pending_row(pending: usize) -> UiNode {
    let label = if pending == 1 {
        "1 request needs your approval".to_owned()
    } else {
        format!("{pending} requests need your approval")
    };
    inset(vec![line(vec![
        icon("clock", UiTone::Muted),
        grow(vec![
            bold(&label),
            text("Review in For you.", TextSize::Xs, UiTone::Muted),
        ]),
    ])])
}

pub(super) fn account(view: &GithubCloudAccountView, pending: usize) -> UiNode {
    let mut rows = if view.connected {
        let name = view.account.as_deref().unwrap_or("GitHub");
        let mut identity = vec![line(vec![
            icon("github", UiTone::Muted),
            bold(&format!("Connected as {name}")),
        ])];
        if let Some(warning) = view.warning.as_deref().filter(|s| !s.trim().is_empty()) {
            identity.push(line(vec![
                icon("triangle-alert", UiTone::Warning),
                grow(vec![text(warning, TextSize::Xs, UiTone::Default)]),
            ]));
        }
        vec![inset(identity)]
    } else {
        vec![inset(vec![
            bold("Connect GitHub"),
            text(
                "Let Nacho work with your repositories.",
                TextSize::Sm,
                UiTone::Muted,
            ),
            token_form(view),
            text(
                "Your token is stored securely in Nacho.",
                TextSize::Xs,
                UiTone::Muted,
            ),
        ])]
    };
    if pending > 0 {
        rows.extend([UiNode::Divider, pending_row(pending)]);
    }
    if view.connected {
        rows.extend([
            UiNode::Divider,
            identity(
                "shield",
                "Default access",
                description(view.policy),
                boxed(
                    NodeStyle {
                        width: Some(176),
                        ..Default::default()
                    },
                    vec![cloud_policy_dropdown(view)],
                ),
            ),
            UiNode::Divider,
            manage(view),
        ]);
    }
    section(rows)
}

fn description(policy: GithubCloudWritePolicy) -> &'static str {
    match policy {
        GithubCloudWritePolicy::ReadOnly => "Nacho can read repositories without making changes.",
        GithubCloudWritePolicy::Ask => {
            "Nacho asks before writing unless a rule or approval allows it."
        }
        GithubCloudWritePolicy::FullAccess => {
            "Nacho can write without asking by default. Rules can still restrict access or branches."
        }
    }
}

fn versions(view: &GithubCloudAccountView) -> Value {
    json!({"expected_generation":view.credential_generation,"expected_policy_revision":view.policy_revision})
}

fn manage(view: &GithubCloudAccountView) -> UiNode {
    let mut approval = versions(view);
    approval["policy"] = json!(view.policy);
    let clear = cloud_action_button(
        "github-cloud-clear-threads",
        "Clear approvals",
        "cloud_clear_thread_grants",
        approval,
    );
    let disconnect = cloud_action_button(
        "github-cloud-disconnect",
        "Disconnect",
        "cloud_disconnect",
        versions(view),
    );
    let reset = cloud_action_button("github-cloud-reset", "Reset", "cloud_reset", versions(view));
    inset(vec![UiNode::Collapsible {
        id: "github-manage".to_owned(),
        title: "Manage account".to_owned(),
        subtitle: None,
        trailing: None,
        icon: Some("settings".to_owned()),
        tone: UiTone::Default,
        default_open: false,
        live: false,
        children: vec![
            identity(
                "message-square",
                "Remembered approvals",
                "Forget “Always accept” choices across all threads. Default access and repository rules stay.",
                clear,
            ),
            UiNode::Divider,
            inset(vec![bold("Replace token"), token_form(view)]),
            UiNode::Divider,
            identity(
                "unlink",
                "Disconnect GitHub",
                "Removes the token and keeps your rules.",
                disconnect,
            ),
            UiNode::Divider,
            identity(
                "trash-2",
                "Reset GitHub",
                "Disconnects, removes rules, and restores Full access.",
                reset,
            ),
        ],
    }])
}

pub(super) fn cloud_policy_label(policy: GithubCloudWritePolicy) -> &'static str {
    match policy {
        GithubCloudWritePolicy::ReadOnly => "Read only",
        GithubCloudWritePolicy::Ask => "Ask before writing",
        GithubCloudWritePolicy::FullAccess => "Full access",
    }
}

fn cloud_action_button(id: &str, label: &str, action: &str, payload: Value) -> UiNode {
    UiNode::ActionButton {
        id: id.to_owned(),
        label: Some(label.to_owned()),
        icon: None,
        tooltip: None,
        variant: if action == "cloud_reset" {
            ButtonVariant::Danger
        } else {
            ButtonVariant::Secondary
        },
        service: services::GITHUB.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: action.to_owned(),
        payload,
        field_ids: Vec::new(),
        disabled: false,
        loading: false,
    }
}

fn token_form(view: &GithubCloudAccountView) -> UiNode {
    let token_input = UiNode::TextInput {
        field_id: "github-cloud-token".to_owned(),
        placeholder: "GitHub access token".to_owned(),
        value: String::new(),
        icon: Some("key-round".to_owned()),
        shortcut_hint: None,
        masked: true,
        service: services::GITHUB.to_owned(),
        plugin_id: ID.to_owned(),
        submit_action: None,
    };
    let connect = UiNode::ActionButton {
        id: "github-cloud-connect".to_owned(),
        label: Some(
            if view.connected {
                "Save token"
            } else {
                "Connect GitHub"
            }
            .to_owned(),
        ),
        icon: None,
        tooltip: None,
        variant: ButtonVariant::Primary,
        service: services::GITHUB.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "cloud_connect".to_owned(),
        payload: json!({
            "auth_mode": "token",
            "expected_generation": view.credential_generation,
            "expected_policy_revision": view.policy_revision
        }),
        field_ids: vec!["github-cloud-token".to_owned()],
        disabled: false,
        loading: false,
    };
    line(vec![grow(vec![token_input]), connect])
}

fn cloud_policy_dropdown(view: &GithubCloudAccountView) -> UiNode {
    let items = [
        GithubCloudWritePolicy::ReadOnly,
        GithubCloudWritePolicy::Ask,
        GithubCloudWritePolicy::FullAccess,
    ]
    .into_iter()
    .map(|policy| DropdownItem {
        id: format!("github-cloud-policy-{}", policy.as_str()),
        label: cloud_policy_label(policy).to_owned(),
        subtitle: None,
        icon: Some(
            match policy {
                GithubCloudWritePolicy::ReadOnly => "eye",
                GithubCloudWritePolicy::Ask => "shield",
                GithubCloudWritePolicy::FullAccess => "shield-off",
            }
            .to_owned(),
        ),
        badge: None,
        group: None,
        group_icon: None,
        subgroup: None,
        subgroup_icon: None,
        detail: None,
        divider: MenuDivider::None,
        active: view.policy == policy,
        disabled: false,
        tone: UiTone::Default,
        service: services::GITHUB.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "cloud_set_policy".to_owned(),
        payload: json!({
            "policy": policy.as_str(),
            "expected_generation": view.credential_generation,
            "expected_policy_revision": view.policy_revision
        }),
        pin: None,
    })
    .collect();
    UiNode::Dropdown {
        id: "github-cloud-policy".to_owned(),
        search_placeholder: None,
        label: cloud_policy_label(view.policy).to_owned(),
        subtitle: None,
        icon: Some("shield".to_owned()),
        avatar: None,
        status_tone: None,
        variant: ButtonVariant::Secondary,
        trigger_style: DropdownTriggerStyle::Default,
        placement: MenuPlacement::Bottom,
        menu_animation: None,
        items,
        side_panel: None,
        header_action: None,
        rail_actions: Vec::new(),
        on_open_action: None,
    }
}
