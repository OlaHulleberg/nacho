use nacho_contracts::runtime::{
    ListRuntimesRes, RuntimeAuthPrompt, RuntimeDeployedResource, RuntimeDeploymentInventory,
    RuntimeReadiness, RuntimeTarget,
};
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, NodeStyle, SurfaceBg, TextSize, UiNode, UiTone,
};
use serde_json::json;

use crate::manifest::SERVICE;
use crate::nodes::{self, Action};
use crate::runtime;

use super::{section_title, settings_group_style};
mod review;

fn expanded_panel_style() -> NodeStyle {
    NodeStyle {
        axis: Axis::Vertical,
        gap: Some(12),
        padding_x: Some(16),
        padding_y: Some(16),
        bg: Some(SurfaceBg::Code),
        border: Some(BorderSide::Top),
        animation: Some(nodes::slide_up()),
        ..NodeStyle::default()
    }
}

pub(super) fn runtimes_section(list: &ListRuntimesRes) -> UiNode {
    let mut rows = Vec::new();
    for (idx, target) in list.runtimes.iter().enumerate() {
        if idx > 0 {
            rows.push(UiNode::Divider);
        }
        rows.push(runtime_row(target, list.default_runtime_id.as_str()));
    }
    let group = nodes::boxed(settings_group_style(), rows);
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(16),
            ..NodeStyle::default()
        },
        vec![
            section_title(
                "Execution Runtimes",
                "Choose where new threads run. Existing threads keep their runtime.",
            ),
            group,
        ],
    )
}

fn runtime_row(target: &RuntimeTarget, default_id: &str) -> UiNode {
    let detail = runtime_description(target);
    let title_items = vec![
        UiNode::StatusDot {
            tone: runtime_tone(target),
            size: Some(6),
        },
        nodes::icon(runtime::icon(target), 14, UiTone::Muted),
        nodes::bold(target.label.as_str(), TextSize::Sm, UiTone::Default),
    ];
    let info = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(4),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![
            nodes::row(6, title_items),
            nodes::text(detail, TextSize::Xs, UiTone::Muted),
        ],
    );
    let action = runtime_action(target, default_id);
    let header = nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            gap: Some(12),
            padding_x: Some(16),
            padding_y: Some(12),
            ..NodeStyle::default()
        },
        vec![info, action],
    );
    let mut blocks = vec![header];
    if let Some(prompt) = target.auth_prompt.as_ref() {
        blocks.push(runtime_auth_prompt_panel(target, prompt));
    } else if let Some(plan) = target.deploy_plan.as_ref() {
        blocks.push(review::panel(target, plan));
    } else if target.readiness == RuntimeReadiness::Ready
        && let Some(inventory) = target.inventory.as_ref()
    {
        blocks.push(runtime_inventory_panel(target, inventory));
    }
    if blocks.len() == 1 {
        return blocks.remove(0);
    }
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            ..NodeStyle::default()
        },
        blocks,
    )
}

fn runtime_auth_prompt_panel(target: &RuntimeTarget, prompt: &RuntimeAuthPrompt) -> UiNode {
    let field_id = format!("runtime-auth-callback-{}", target.id);
    let link = if is_safe_auth_url(&prompt.auth_url) {
        UiNode::Markdown {
            id: format!("runtime-auth-link-{}", target.id),
            content: format!("[Open sign-in page](<{}>)", prompt.auth_url),
            stream_smooth: false,
        }
    } else {
        nodes::text(prompt.auth_url.as_str(), TextSize::Xs, UiTone::Muted)
    };
    let copy = Action::new(
        &format!("runtime-auth-copy-{}", target.id),
        "client.clipboard",
        "copy",
    )
    .plugin_id(&target.plugin_id)
    .icon("copy")
    .label("Copy link")
    .variant(ButtonVariant::Secondary)
    .payload(json!({ "text": &prompt.auth_url }))
    .build();
    let mut children = vec![
        nodes::bold(prompt.title.as_str(), TextSize::Sm, UiTone::Default),
        nodes::text(prompt.instructions.as_str(), TextSize::Xs, UiTone::Muted),
        nodes::row(8, vec![link, copy]),
    ];
    if let Some(error) = prompt.error.as_deref().filter(|s| !s.trim().is_empty()) {
        children.push(nodes::text(error, TextSize::Xs, UiTone::Danger));
    }
    children.push(auth_callback_input(target, prompt, &field_id));
    children.push(auth_prompt_actions(target, prompt, &field_id));
    nodes::boxed(expanded_panel_style(), children)
}

fn is_safe_auth_url(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once(":/") else {
        return false;
    };
    scheme == "https"
        && rest.starts_with('/')
        && !url
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || matches!(ch, '<' | '>' | '(' | ')'))
}

fn auth_callback_input(
    target: &RuntimeTarget,
    prompt: &RuntimeAuthPrompt,
    field_id: &str,
) -> UiNode {
    UiNode::TextInput {
        field_id: field_id.to_owned(),
        placeholder: prompt
            .callback_placeholder
            .clone()
            .unwrap_or_else(|| "Paste redirect URL".to_owned()),
        value: String::new(),
        icon: Some("link".to_owned()),
        shortcut_hint: None,
        masked: false,
        service: target.service.clone(),
        plugin_id: target.plugin_id.clone(),
        submit_action: Some(prompt.submit_action.clone()),
    }
}

fn auth_prompt_actions(
    target: &RuntimeTarget,
    prompt: &RuntimeAuthPrompt,
    field_id: &str,
) -> UiNode {
    let mut buttons = vec![
        Action::new(
            &format!("runtime-auth-submit-{}", target.id),
            &target.service,
            &prompt.submit_action,
        )
        .plugin_id(&target.plugin_id)
        .icon("check")
        .label(&prompt.submit_label)
        .variant(ButtonVariant::Primary)
        .fields(&[field_id])
        .build(),
    ];
    if let Some(cancel) = prompt.cancel_action.as_deref() {
        buttons.push(
            Action::new(
                &format!("runtime-auth-cancel-{}", target.id),
                &target.service,
                cancel,
            )
            .plugin_id(&target.plugin_id)
            .label("Cancel")
            .variant(ButtonVariant::Ghost)
            .build(),
        );
    }
    nodes::row(8, buttons)
}

fn runtime_inventory_panel(
    target: &RuntimeTarget,
    inventory: &RuntimeDeploymentInventory,
) -> UiNode {
    let mut children = vec![inventory_summary_row(target, inventory)];
    if let Some(endpoint) = inventory.endpoint.as_deref().filter(|s| !s.is_empty()) {
        children.push(nodes::row(
            6,
            vec![
                nodes::icon("globe", 12, UiTone::Muted),
                nodes::text(endpoint, TextSize::Xs, UiTone::Muted),
            ],
        ));
    }
    if !inventory.resources.is_empty() {
        let rows = inventory
            .resources
            .iter()
            .map(deployed_resource_row)
            .collect::<Vec<_>>();
        children.push(nodes::boxed(
            NodeStyle {
                axis: Axis::Vertical,
                gap: Some(6),
                padding_x: Some(12),
                padding_y: Some(10),
                radius: Some(8),
                bg: Some(SurfaceBg::Card),
                border: Some(BorderSide::All),
                ..NodeStyle::default()
            },
            rows,
        ));
    }
    if let Some(note) = inventory.note.as_deref().filter(|s| !s.is_empty()) {
        children.push(nodes::text(note, TextSize::Xs, UiTone::Muted));
    }
    nodes::boxed(expanded_panel_style(), children)
}

fn inventory_summary_row(target: &RuntimeTarget, inventory: &RuntimeDeploymentInventory) -> UiNode {
    let active_tone = if inventory.active_instances > 0 {
        UiTone::Success
    } else {
        UiTone::Muted
    };
    let stats = nodes::row(
        8,
        vec![
            nodes::bold("Deployed by Nacho", TextSize::Xs, UiTone::Default),
            nodes::badge(
                format!("{} active", inventory.active_instances),
                active_tone,
            ),
            nodes::badge(
                format!("{} standby", inventory.standby_instances),
                UiTone::Muted,
            ),
        ],
    );
    let mut actions = Vec::new();
    if let Some(btn) = update_action_btn(target, inventory) {
        actions.push(btn);
    }
    if let Some(sleep_action) = inventory.sleep_all_action.as_deref()
        && inventory.active_instances > 0
    {
        actions.push(
            Action::new(
                &format!("runtime-sleep-all-{}", target.id),
                &target.service,
                sleep_action,
            )
            .plugin_id(&target.plugin_id)
            .icon("moon")
            .label("Sleep active")
            .variant(ButtonVariant::Ghost)
            .build(),
        );
    }
    if let Some(refresh) = inventory.refresh_action.as_deref() {
        actions.push(
            Action::new(
                &format!("runtime-refresh-{}", target.id),
                &target.service,
                refresh,
            )
            .plugin_id(&target.plugin_id)
            .icon("refresh-cw")
            .label("Refresh")
            .variant(ButtonVariant::Ghost)
            .build(),
        );
    }
    UiNode::Column {
        gap: 8,
        children: vec![stats, nodes::row(8, actions)],
    }
}

fn update_action_btn(
    target: &RuntimeTarget,
    inventory: &RuntimeDeploymentInventory,
) -> Option<UiNode> {
    let update_action = inventory.update_action.as_deref()?;
    let fallback = if inventory.update_available {
        "Update"
    } else {
        "Redeploy"
    };
    let label = inventory.update_label.as_deref().unwrap_or(fallback);
    let variant = if inventory.update_available {
        ButtonVariant::Primary
    } else {
        ButtonVariant::Ghost
    };
    Some(
        Action::new(
            &format!("runtime-update-{}", target.id),
            &target.service,
            update_action,
        )
        .plugin_id(&target.plugin_id)
        .icon("upload")
        .label(label)
        .variant(variant)
        .build(),
    )
}

fn deployed_resource_row(res: &RuntimeDeployedResource) -> UiNode {
    let tone = parse_tone(&res.tone);
    let mut info = vec![nodes::row(
        6,
        vec![
            UiNode::StatusDot {
                tone,
                size: Some(6),
            },
            nodes::text(res.kind.as_str(), TextSize::Xs, UiTone::Muted),
            nodes::bold(res.name.as_str(), TextSize::Xs, UiTone::Default),
        ],
    )];
    if let Some(detail) = res.detail.as_deref().filter(|s| !s.is_empty()) {
        info.push(nodes::text(detail, TextSize::Xs, UiTone::Muted));
    }
    let left = UiNode::Column {
        gap: 4,
        children: info,
    };
    UiNode::Column {
        gap: 4,
        children: vec![left, nodes::text(res.status.as_str(), TextSize::Xs, tone)],
    }
}

fn parse_tone(name: &str) -> UiTone {
    match name {
        "success" => UiTone::Success,
        "warning" => UiTone::Warning,
        "danger" => UiTone::Danger,
        "accent" => UiTone::Accent,
        _ => UiTone::Muted,
    }
}

fn runtime_description(target: &RuntimeTarget) -> String {
    match target
        .status_detail
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        Some(detail) if !target.description.is_empty() => {
            format!("{detail} · {}", target.description)
        }
        Some(detail) => detail.to_owned(),
        None => target.description.clone(),
    }
}

fn runtime_tone(target: &RuntimeTarget) -> UiTone {
    match target.readiness {
        RuntimeReadiness::Ready => UiTone::Success,
        RuntimeReadiness::Error => UiTone::Danger,
        RuntimeReadiness::NeedsAuth | RuntimeReadiness::SettingUp => UiTone::Warning,
    }
}

fn runtime_action(target: &RuntimeTarget, default_id: &str) -> UiNode {
    if target.auth_prompt.is_some() {
        return nodes::badge("Signing in…", UiTone::Warning);
    }
    if let Some(plan) = &target.deploy_plan {
        return review::cancel(target, plan, "header")
            .unwrap_or_else(|| nodes::badge("Review", UiTone::Muted));
    }
    if target.readiness != RuntimeReadiness::Ready {
        let Some(action) = target.connect_action.as_deref() else {
            let label = match target.readiness {
                RuntimeReadiness::NeedsAuth => "Sign-in required",
                RuntimeReadiness::SettingUp => "Setting up…",
                _ => "Unavailable",
            };
            return nodes::badge(label, runtime_tone(target));
        };
        let label = target.connect_label.as_deref().unwrap_or("Connect");
        return Action::new(
            &format!("runtime-connect-{}", target.id),
            &target.service,
            action,
        )
        .plugin_id(&target.plugin_id)
        .icon(runtime::icon(target))
        .label(label)
        .variant(ButtonVariant::Primary)
        .disabled(target.readiness == RuntimeReadiness::SettingUp)
        .build();
    }
    ready_action(target, default_id)
}

fn ready_action(target: &RuntimeTarget, default_id: &str) -> UiNode {
    let primary = if target.id == default_id {
        nodes::badge("Default", UiTone::Accent)
    } else {
        Action::new(
            &format!("runtime-default-{}", target.id),
            SERVICE,
            "set_default_runtime",
        )
        .label("Use as default")
        .variant(ButtonVariant::Secondary)
        .payload(json!({ "runtime_id": &target.id }))
        .build()
    };
    if let Some(action) = target.disconnect_action.as_deref() {
        let disconnect = Action::new(
            &format!("runtime-disconnect-{}", target.id),
            &target.service,
            action,
        )
        .plugin_id(&target.plugin_id)
        .icon("log-out")
        .label("Disconnect")
        .variant(ButtonVariant::Danger)
        .build();
        return nodes::boxed(
            NodeStyle {
                gap: Some(8),
                ..Default::default()
            },
            vec![primary, disconnect],
        );
    }
    primary
}
