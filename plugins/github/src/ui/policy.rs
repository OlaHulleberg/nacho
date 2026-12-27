use nacho_contracts::ui::{DropdownItem, DropdownTriggerStyle, MenuDivider, MenuPlacement};

use super::*;

const APP_INSTALL_URL: &str = "https://github.com/apps/nacho-harness-cloud/installations/new";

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

pub(super) fn account(
    view: &GithubCloudAccountView,
    pending: usize,
    allow_gh_cli: bool,
    gh_cli_ready: bool,
) -> UiNode {
    let mut rows = if view.connected {
        vec![connected_identity(view)]
    } else if let Some(flow) = view.device_flow.as_ref() {
        vec![device_pending_panel(view, flow, allow_gh_cli)]
    } else {
        vec![connect_panel(view, allow_gh_cli, gh_cli_ready)]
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
            git_identity(view),
            UiNode::Divider,
            coauthor_commits(view),
            UiNode::Divider,
            manage(view, allow_gh_cli),
        ]);
    }
    section(rows)
}

fn coauthor_commits(view: &GithubCloudAccountView) -> UiNode {
    let toggle = UiNode::ToggleSwitch {
        id: "github-coauthor-commits".to_owned(),
        label: None,
        checked: view.coauthor_commits,
        service: services::GITHUB.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "cloud_set_coauthor_commits".to_owned(),
        payload: json!({
            "expected_generation": view.credential_generation,
            "expected_policy_revision": view.policy_revision,
            "expected_git_identity_revision": view.git_identity_revision,
            "coauthor_commits": view.coauthor_commits
        }),
    };
    inset(vec![line(vec![
        icon("git-branch", UiTone::Muted),
        grow(vec![
            bold("Co-author Nacho on commits"),
            text(
                "Add Co-authored-by: Nacho to commits made in cloud workspaces and through GitHub tools.",
                TextSize::Xs,
                UiTone::Muted,
            ),
        ]),
        toggle,
    ])])
}

fn git_identity_inputs(view: &GithubCloudAccountView) -> Vec<UiNode> {
    vec![
        UiNode::TextInput {
            field_id: "github-git-name".to_owned(),
            placeholder: format!("Default: {}", view.git_identity.name),
            value: view.git_name_override.clone().unwrap_or_default(),
            icon: None,
            shortcut_hint: None,
            masked: false,
            service: services::GITHUB.to_owned(),
            plugin_id: ID.to_owned(),
            submit_action: None,
        },
        UiNode::TextInput {
            field_id: "github-git-email".to_owned(),
            placeholder: format!("Default: {}", view.git_identity.email),
            value: view.git_email_override.clone().unwrap_or_default(),
            icon: None,
            shortcut_hint: None,
            masked: false,
            service: services::GITHUB.to_owned(),
            plugin_id: ID.to_owned(),
            submit_action: None,
        },
    ]
}

fn git_identity_actions(view: &GithubCloudAccountView) -> Vec<UiNode> {
    let payload = json!({
        "expected_generation": view.credential_generation,
        "expected_policy_revision": view.policy_revision,
        "expected_git_identity_revision": view.git_identity_revision
    });
    let mut actions = vec![UiNode::ActionButton {
        hold_menu: Vec::new(),
        id: "github-git-identity-save".to_owned(),
        label: Some("Save identity".to_owned()),
        icon: None,
        tooltip: None,
        variant: ButtonVariant::Secondary,
        service: services::GITHUB.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "cloud_set_git_identity".to_owned(),
        payload: payload.clone(),
        field_ids: vec!["github-git-name".to_owned(), "github-git-email".to_owned()],
        disabled: false,
        loading: false,
    }];
    if view.git_name_override.is_some() || view.git_email_override.is_some() {
        actions.push(UiNode::ActionButton {
            hold_menu: Vec::new(),
            id: "github-git-identity-reset".to_owned(),
            label: Some("Use GitHub defaults".to_owned()),
            icon: None,
            tooltip: None,
            variant: ButtonVariant::Ghost,
            service: services::GITHUB.to_owned(),
            plugin_id: ID.to_owned(),
            action_id: "cloud_reset_git_identity".to_owned(),
            payload,
            field_ids: Vec::new(),
            disabled: false,
            loading: false,
        });
    }
    actions
}

fn git_identity(view: &GithubCloudAccountView) -> UiNode {
    inset(vec![
        line(vec![
            icon("user", UiTone::Muted),
            grow(vec![
                bold("Git identity"),
                text(
                    "Name and email for commits in cloud workspaces. Leave empty to use your GitHub identity.",
                    TextSize::Xs,
                    UiTone::Muted,
                ),
            ]),
        ]),
        column(6, git_identity_inputs(view)),
        line(git_identity_actions(view)),
    ])
}

fn connected_identity(view: &GithubCloudAccountView) -> UiNode {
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
    if view.auth_mode == Some(GithubAuthMode::AppUser) {
        identity.push(line(vec![
            grow(vec![UiNode::Markdown {
                id: "github-app-install-link".to_owned(),
                content: format!("[Install or manage repositories on GitHub]({APP_INSTALL_URL})"),
                stream_smooth: false,
            }]),
            cloud_action_button(
                "github-cloud-check-installation",
                "Check access",
                "cloud_check_installation",
                versions(view),
            ),
        ]));
    }
    inset(identity)
}

fn connect_panel(
    view: &GithubCloudAccountView,
    allow_gh_cli: bool,
    gh_cli_ready: bool,
) -> UiNode {
    let mut form = vec![
        bold("Connect GitHub"),
        text(
            "Let Nacho work with your repositories.",
            TextSize::Sm,
            UiTone::Muted,
        ),
        device_start_row(view),
    ];
    if allow_gh_cli && gh_cli_ready {
        form.push(line(vec![
            grow(vec![text(
                "Or use your local GitHub CLI login.",
                TextSize::Xs,
                UiTone::Muted,
            )]),
            gh_cli_action_button(view, "Continue with gh CLI", ButtonVariant::Secondary),
        ]));
    }
    form.push(UiNode::Collapsible {
        id: "github-cloud-token-fallback".to_owned(),
        title: "Use a personal access token".to_owned(),
        subtitle: None,
        trailing: None,
        icon: Some("key-round".to_owned()),
        tone: UiTone::Default,
        default_open: false,
        live: false,
        children: vec![token_form(view, false)],
    });
    form.push(text(
        "Stored only in your own Nacho deployment, never on central Nacho infrastructure. Only you can access it.",
        TextSize::Xs,
        UiTone::Muted,
    ));
    inset(form)
}

fn device_start_row(view: &GithubCloudAccountView) -> UiNode {
    line(vec![
        grow(vec![
            bold("Use your GitHub account"),
            text(
                "Authorize Nacho on GitHub without copying a token.",
                TextSize::Xs,
                UiTone::Muted,
            ),
        ]),
        device_start_button(view),
    ])
}

fn device_pending_panel(
    view: &GithubCloudAccountView,
    flow: &GithubCloudDeviceFlowView,
    desktop: bool,
) -> UiNode {
    let code = UiNode::RichText {
        value: flow.user_code.clone(),
        size: TextSize::Lg,
        tone: UiTone::Default,
        bold: true,
        mono: true,
        truncate: false,
        color: None,
        size_px: None,
        weight: None,
    };
    let mut actions = vec![
        device_check_button(view),
        device_copy_button(&flow.user_code),
        device_cancel_button(view),
    ];
    if desktop {
        actions.push(device_open_button(&flow.verification_uri));
    }
    inset(vec![
        bold("Authorize GitHub"),
        text(
            "Enter this code on GitHub to connect Nacho.",
            TextSize::Sm,
            UiTone::Muted,
        ),
        boxed(
            NodeStyle {
                padding_x: Some(12),
                padding_y: Some(10),
                radius: Some(8),
                bg: Some(SurfaceBg::Hover),
                ..Default::default()
            },
            vec![code],
        ),
        line(actions),
        UiNode::Markdown {
            id: "github-device-link".to_owned(),
            content: format!("[Open GitHub device sign-in]({})", flow.verification_uri),
            stream_smooth: false,
        },
        text(
            "Waiting for you to authorize Nacho on GitHub. Your GitHub authorization is stored only in your own Nacho deployment.",
            TextSize::Xs,
            UiTone::Muted,
        ),
    ])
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

fn manage(view: &GithubCloudAccountView, allow_gh_cli: bool) -> UiNode {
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
            token_management(view, allow_gh_cli),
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

fn token_management(view: &GithubCloudAccountView, allow_gh_cli: bool) -> UiNode {
    let mut form = vec![bold("Replace token"), token_form(view, true)];
    if allow_gh_cli {
        form.push(line(vec![
            grow(vec![text(
                "Or use your local GitHub CLI login.",
                TextSize::Xs,
                UiTone::Muted,
            )]),
            gh_cli_button(view),
        ]));
    }
    form.push(text(
        "Your token stays in your own Nacho deployment. Central Nacho never receives or stores it.",
        TextSize::Xs,
        UiTone::Muted,
    ));
    inset(form)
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
        hold_menu: Vec::new(),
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

fn gh_cli_button(view: &GithubCloudAccountView) -> UiNode {
    gh_cli_action_button(view, "Use gh CLI", ButtonVariant::Secondary)
}

fn device_start_button(view: &GithubCloudAccountView) -> UiNode {
    UiNode::ActionButton {
        hold_menu: Vec::new(),
        id: "github-device-start".to_owned(),
        label: Some("Connect with GitHub".to_owned()),
        icon: Some("github".to_owned()),
        tooltip: None,
        variant: ButtonVariant::Primary,
        service: services::GITHUB.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "cloud_device_start".to_owned(),
        payload: versions(view),
        field_ids: Vec::new(),
        disabled: false,
        loading: false,
    }
}

fn device_check_button(view: &GithubCloudAccountView) -> UiNode {
    UiNode::ActionButton {
        hold_menu: Vec::new(),
        id: "github-device-check".to_owned(),
        label: Some("Check connection".to_owned()),
        icon: Some("refresh-cw".to_owned()),
        tooltip: None,
        variant: ButtonVariant::Primary,
        service: services::GITHUB.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "cloud_device_poll".to_owned(),
        payload: versions(view),
        field_ids: Vec::new(),
        disabled: false,
        loading: false,
    }
}

fn device_copy_button(code: &str) -> UiNode {
    UiNode::ActionButton {
        hold_menu: Vec::new(),
        id: "github-device-copy".to_owned(),
        label: Some("Copy code".to_owned()),
        icon: Some("copy".to_owned()),
        tooltip: None,
        variant: ButtonVariant::Secondary,
        service: "client.clipboard".to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "copy".to_owned(),
        payload: json!({"text": code}),
        field_ids: Vec::new(),
        disabled: false,
        loading: false,
    }
}

fn device_cancel_button(view: &GithubCloudAccountView) -> UiNode {
    UiNode::ActionButton {
        hold_menu: Vec::new(),
        id: "github-device-cancel".to_owned(),
        label: Some("Cancel".to_owned()),
        icon: None,
        tooltip: None,
        variant: ButtonVariant::Secondary,
        service: services::GITHUB.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "cloud_device_cancel".to_owned(),
        payload: versions(view),
        field_ids: Vec::new(),
        disabled: false,
        loading: false,
    }
}

fn device_open_button(url: &str) -> UiNode {
    UiNode::ActionButton {
        hold_menu: Vec::new(),
        id: "github-device-open".to_owned(),
        label: Some("Open browser".to_owned()),
        icon: Some("external-link".to_owned()),
        tooltip: None,
        variant: ButtonVariant::Secondary,
        service: services::GITHUB.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "cloud_device_open".to_owned(),
        payload: json!({"url": url}),
        field_ids: Vec::new(),
        disabled: false,
        loading: false,
    }
}

fn gh_cli_action_button(
    view: &GithubCloudAccountView,
    label: &str,
    variant: ButtonVariant,
) -> UiNode {
    UiNode::ActionButton {
        hold_menu: Vec::new(),
        id: "github-cloud-gh-cli".to_owned(),
        label: Some(label.to_owned()),
        icon: Some("terminal".to_owned()),
        tooltip: Some("Uses the GitHub CLI login from this computer.".to_owned()),
        variant,
        service: services::GITHUB.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "cloud_connect_gh_cli".to_owned(),
        payload: json!({
            "auth_mode": "token",
            "expected_generation": view.credential_generation,
            "expected_policy_revision": view.policy_revision
        }),
        field_ids: Vec::new(),
        disabled: false,
        loading: false,
    }
}

fn token_form(view: &GithubCloudAccountView, primary: bool) -> UiNode {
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
        hold_menu: Vec::new(),
        id: "github-cloud-connect".to_owned(),
        label: Some(
            if view.connected {
                "Save token"
            } else {
                "Connect with token"
            }
            .to_owned(),
        ),
        icon: None,
        tooltip: None,
        variant: if primary {
            ButtonVariant::Primary
        } else {
            ButtonVariant::Secondary
        },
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
