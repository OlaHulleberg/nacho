use nacho_contracts::ui::{DropdownItem, DropdownTriggerStyle, MenuDivider, MenuPlacement};

use super::*;

pub(super) fn group(policy: WritePolicy, pending: usize) -> UiNode {
    let (_, description, _) = write_policy_meta(policy);
    let policy_row = identity(
        "shield",
        "Local write access",
        description,
        boxed(
            NodeStyle {
                width: Some(176),
                ..Default::default()
            },
            vec![write_policy_dropdown(policy)],
        ),
    );
    let mut rows = vec![
        policy_row,
        UiNode::Divider,
        identity(
            "message-square",
            "Thread approvals",
            "Clear “Always accept” choices on this device. Keep the default and repository rules.",
            button(
                "github-clear-threads",
                "Clear approvals",
                "clear_thread_grants",
                None,
            ),
        ),
    ];
    if pending > 0 {
        rows.push(UiNode::Divider);
        rows.push(pending_row(pending));
    }
    section(rows)
}

pub(super) fn pending_row(pending: usize) -> UiNode {
    let plural = if pending == 1 { "" } else { "s" };
    let label = format!("{pending} pending write approval{plural}");
    inset(vec![line(vec![
        icon("clock", UiTone::Muted),
        grow(vec![
            text(&label, TextSize::Sm, UiTone::Default),
            text(
                "Open a request in For you to review it in its thread.",
                TextSize::Xs,
                UiTone::Muted,
            ),
        ]),
    ])])
}

fn write_policy_meta(policy: WritePolicy) -> (&'static str, &'static str, &'static str) {
    match policy {
        WritePolicy::FullAccess => (
            "Full access",
            "Allow writes by default. Repository rules can restrict access.",
            "shield-off",
        ),
        WritePolicy::Ask => (
            "Ask before writing",
            "Ask before writing unless a repository rule or thread approval allows it.",
            "shield",
        ),
    }
}

fn write_policy_dropdown(active: WritePolicy) -> UiNode {
    let (active_label, _, active_icon) = write_policy_meta(active);
    let items = [WritePolicy::FullAccess, WritePolicy::Ask]
        .into_iter()
        .map(|policy| {
            let (label, description, icon) = write_policy_meta(policy);
            DropdownItem {
                id: format!("github-write-policy-{}", policy.as_str()),
                label: label.to_owned(),
                subtitle: Some(description.to_owned()),
                icon: Some(icon.to_owned()),
                badge: None,
                group: None,
                group_icon: None,
                subgroup: None,
                subgroup_icon: None,
                detail: None,
                divider: MenuDivider::None,
                active: active == policy,
                disabled: false,
                tone: UiTone::Default,
                service: services::GITHUB.to_owned(),
                plugin_id: ID.to_owned(),
                action_id: "set_write_policy".to_owned(),
                payload: json!({ "policy": policy.as_str() }),
                pin: None,
            }
        })
        .collect();
    UiNode::Dropdown {
        id: "github-write-policy".to_owned(),
        search_placeholder: None,
        label: active_label.to_owned(),
        subtitle: None,
        icon: Some(active_icon.to_owned()),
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

pub(super) fn cloud_account(
    view: Option<&GithubCloudAccountView>,
    errors: &[String],
    allow_mutations: bool,
) -> UiNode {
    let mut rows = vec![inset(vec![line(vec![
        icon("cloud", UiTone::Muted),
        grow(vec![
            bold("Cloud account"),
            text(
                "Cloud sessions and Git pushes use this account. Credentials stay encrypted in the Cloud.",
                TextSize::Xs,
                UiTone::Muted,
            ),
        ]),
    ])])];
    match view {
        Some(view) => rows.extend(cloud_connected_rows(view, allow_mutations)),
        None if !errors.is_empty() => {}
        None => rows.push(inset(vec![text(
            "Cloud GitHub settings are unavailable. Reconnect a ready Cloud runtime to manage the Cloud account.",
            TextSize::Xs,
            UiTone::Muted,
        )])),
    }
    for message in errors {
        rows.push(inset(vec![line(vec![
            icon("triangle-alert", UiTone::Warning),
            grow(vec![text(message, TextSize::Xs, UiTone::Default)]),
        ])]));
    }
    section(rows)
}

fn cloud_connected_rows(view: &GithubCloudAccountView, allow_mutations: bool) -> Vec<UiNode> {
    let mut rows = Vec::new();
    if view.connected {
        let account_name = view.account.as_deref().unwrap_or("GitHub");
        let mode = auth_label(view.auth_mode);
        let detail = format!(
            "{mode} · Default access · {}",
            cloud_policy_label(view.policy)
        );
        let controls = if allow_mutations {
            cloud_controls(view)
        } else {
            line(vec![cloud_policy_dropdown(view)])
        };
        rows.push(inset(vec![line(vec![
            icon("github", UiTone::Muted),
            grow(vec![
                bold(&format!("Connected as {account_name}")),
                text(&detail, TextSize::Xs, UiTone::Muted),
                controls,
            ]),
        ])]));
        rows.push(UiNode::Divider);
        rows.push(cloud_thread_approvals(view));
    } else {
        rows.push(inset(vec![text(
            "Not connected. Connect a GitHub token in Cloud settings to let Cloud sessions read and write GitHub.",
            TextSize::Xs,
            UiTone::Default,
        )]));
        if allow_mutations {
            rows.push(cloud_connect_form(view));
        }
    }
    if let Some(warning) = view.warning.as_deref() {
        rows.push(line(vec![
            icon("triangle-alert", UiTone::Warning),
            grow(vec![text(warning, TextSize::Xs, UiTone::Default)]),
        ]));
    }
    rows
}

fn cloud_thread_approvals(view: &GithubCloudAccountView) -> UiNode {
    let payload = json!({
        "policy": view.policy,
        "expected_generation": view.credential_generation,
        "expected_policy_revision": view.policy_revision,
    });
    let clear = cloud_action_button(
        "github-cloud-clear-threads",
        "Clear approvals",
        "cloud_clear_thread_grants",
        payload,
    );
    identity(
        "message-square",
        "Thread approvals",
        "Clear “Always accept” choices across Cloud threads. Keep the default and repository rules.",
        clear,
    )
}

pub(super) fn cloud_policy_label(policy: GithubCloudWritePolicy) -> &'static str {
    match policy {
        GithubCloudWritePolicy::ReadOnly => "Read only",
        GithubCloudWritePolicy::Ask => "Ask before writing",
        GithubCloudWritePolicy::FullAccess => "Full access",
    }
}

fn cloud_controls(view: &GithubCloudAccountView) -> UiNode {
    let payload = json!({
        "expected_generation": view.credential_generation,
        "expected_policy_revision": view.policy_revision
    });
    line(vec![
        cloud_policy_dropdown(view),
        cloud_action_button("github-cloud-disconnect", "Disconnect", "cloud_disconnect", payload.clone()),
        cloud_action_button("github-cloud-reset", "Reset", "cloud_reset", payload),
    ])
}

fn cloud_action_button(id: &str, label: &str, action: &str, payload: Value) -> UiNode {
    UiNode::ActionButton {
        id: id.to_owned(),
        label: Some(label.to_owned()),
        icon: None,
        tooltip: None,
        variant: ButtonVariant::Secondary,
        service: services::GITHUB.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: action.to_owned(),
        payload,
        field_ids: Vec::new(),
        disabled: false,
        loading: false,
    }
}

fn cloud_connect_form(view: &GithubCloudAccountView) -> UiNode {
    let token_input = UiNode::TextInput {
        field_id: "github-cloud-token".to_owned(),
        placeholder: "Cloud GitHub token".to_owned(),
        value: String::new(),
        icon: Some("key-round".to_owned()),
        shortcut_hint: None,
        masked: true,
        service: services::GITHUB.to_owned(),
        plugin_id: ID.to_owned(),
        submit_action: Some("cloud_connect".to_owned()),
    };
    let connect = UiNode::ActionButton {
        id: "github-cloud-connect".to_owned(),
        label: Some("Connect Cloud account".to_owned()),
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
    inset(vec![line(vec![grow(vec![token_input]), connect])])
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
