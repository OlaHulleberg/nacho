use nacho_contracts::runtime::{
    RuntimeAuthPrompt, RuntimeDeployPlan, RuntimeDeployResource, RuntimeDeployedResource,
    RuntimeDeploymentInventory, RuntimeReadiness, RuntimeTarget,
};
use nacho_contracts::ui::{
    Axis, BorderSide, ButtonVariant, Justify, NodeStyle, SurfaceBg, TextSize, UiNode, UiTone,
};
use serde_json::{Value, json};

use crate::manifest::{ID, UI_SERVICE};
use crate::ui::primitives::{Btn, badge, bold, boxed, hrow, input_with_action, text, vcol};

pub(crate) fn render_runtime_body(target: &RuntimeTarget) -> Vec<UiNode> {
    if let Some(prompt) = &target.auth_prompt {
        return auth_prompt_nodes(target, prompt);
    }
    if let Some(plan) = &target.deploy_plan {
        return deploy_plan_nodes(target, plan);
    }
    if target.readiness == RuntimeReadiness::SettingUp {
        let status = target
            .status_detail
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Setting up...".to_owned());
        return vec![boxed(
            card_style(),
            vec![UiNode::Spinner {
                size: Some(14),
                label: Some(status),
            }],
        )];
    }
    if target.readiness == RuntimeReadiness::Ready
        && let Some(inventory) = &target.inventory
    {
        return inventory_nodes(target, inventory);
    }
    if target.readiness != RuntimeReadiness::Ready
        && let Some(action) = &target.connect_action
    {
        let label = target.connect_label.as_deref().unwrap_or("Connect");
        let desc = target
            .status_detail
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(target.description.as_str());
        let btn = runtime_proxy_btn(
            target,
            RtBtn {
                id: format!("compute-rt-connect-{}", target.id),
                label,
                icon: Some("log-in"),
                variant: ButtonVariant::Primary,
                action_id: action,
            },
        );
        return vec![boxed(
            card_style(),
            vec![
                text(desc, TextSize::Xs, UiTone::Muted),
                hrow(8, Justify::Start, vec![btn]),
            ],
        )];
    }
    Vec::new()
}

pub(crate) fn disconnect_button(target: &RuntimeTarget) -> Option<UiNode> {
    if target.readiness != RuntimeReadiness::Ready {
        return None;
    }
    let action = target.disconnect_action.as_deref()?;
    Some(runtime_proxy_btn(
        target,
        RtBtn {
            id: format!("compute-rt-disconnect-{}", target.id),
            label: "Disconnect",
            icon: Some("log-out"),
            variant: ButtonVariant::Danger,
            action_id: action,
        },
    ))
}

fn auth_prompt_nodes(target: &RuntimeTarget, prompt: &RuntimeAuthPrompt) -> Vec<UiNode> {
    let field_id = format!("compute-rt-auth-{}", target.id);
    let open = Btn::ui(format!("compute-rt-open-{}", target.id), "open_auth_url")
        .label("Open sign-in page")
        .icon("external-link")
        .variant(ButtonVariant::Secondary)
        .payload(json!({ "url": prompt.auth_url }))
        .build();
    let mut nodes = vec![
        bold(&prompt.title, TextSize::Sm, UiTone::Default),
        text(&prompt.instructions, TextSize::Xs, UiTone::Muted),
        open,
        UiNode::SelectableText {
            id: format!("compute-rt-url-{}", target.id),
            value: prompt.auth_url.clone(),
            size: TextSize::Xs,
            tone: UiTone::Muted,
        },
    ];
    if let Some(err) = prompt.error.as_deref().filter(|s| !s.trim().is_empty()) {
        nodes.push(text(err, TextSize::Xs, UiTone::Danger));
    }
    nodes.push(auth_callback_row(target, prompt, &field_id));
    if let Some(cancel) = prompt.cancel_action.as_deref() {
        nodes.push(runtime_proxy_btn(
            target,
            RtBtn {
                id: format!("compute-rt-cancel-auth-{}", target.id),
                label: "Cancel",
                icon: None,
                variant: ButtonVariant::Ghost,
                action_id: cancel,
            },
        ));
    }
    nodes
}

fn auth_callback_row(
    target: &RuntimeTarget,
    prompt: &RuntimeAuthPrompt,
    field_id: &str,
) -> UiNode {
    let input = UiNode::TextInput {
        field_id: field_id.to_owned(),
        placeholder: prompt
            .callback_placeholder
            .clone()
            .unwrap_or_else(|| "Paste redirect URL".to_owned()),
        value: String::new(),
        icon: Some("link".to_owned()),
        shortcut_hint: None,
        masked: false,
        service: UI_SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        submit_action: Some("submit_provider_field".to_owned()),
    };
    let submit = Btn::ui(
        format!("compute-rt-submit-auth-{}", target.id),
        "run_provider_action",
    )
    .label(&prompt.submit_label)
    .icon("check")
    .variant(ButtonVariant::Primary)
    .payload(json!({
        "service": target.service,
        "plugin_id": target.plugin_id,
        "action_id": prompt.submit_action,
        "payload": Value::Null,
    }))
    .fields(vec![field_id.to_owned()])
    .build();
    input_with_action(input, submit)
}

fn deploy_plan_nodes(target: &RuntimeTarget, plan: &RuntimeDeployPlan) -> Vec<UiNode> {
    let mut nodes = vec![
        bold(&plan.title, TextSize::Sm, UiTone::Default),
        text(&plan.summary, TextSize::Xs, UiTone::Muted),
    ];
    if !plan.resources.is_empty() {
        let rows = plan.resources.iter().map(deploy_resource_row).collect();
        nodes.push(boxed(card_style(), rows));
    }
    for note in &plan.cost_notes {
        nodes.push(text(note, TextSize::Xs, UiTone::Muted));
    }
    let mut actions = vec![runtime_proxy_btn(
        target,
        RtBtn {
            id: format!("compute-rt-confirm-{}", target.id),
            label: &plan.confirm_label,
            icon: Some("check"),
            variant: ButtonVariant::Primary,
            action_id: &plan.confirm_action,
        },
    )];
    if let Some(cancel) = plan.cancel_action.as_deref() {
        actions.push(runtime_proxy_btn(
            target,
            RtBtn {
                id: format!("compute-rt-cancel-{}", target.id),
                label: "Cancel",
                icon: None,
                variant: ButtonVariant::Ghost,
                action_id: cancel,
            },
        ));
    }
    nodes.push(hrow(8, Justify::Start, actions));
    nodes
}

fn deploy_resource_row(res: &RuntimeDeployResource) -> UiNode {
    let left = vcol(
        2,
        vec![
            hrow(
                6,
                Justify::Start,
                vec![
                    badge(&res.kind, UiTone::Muted),
                    bold(&res.name, TextSize::Xs, UiTone::Default),
                ],
            ),
            text(&res.spec, TextSize::Xs, UiTone::Muted),
        ],
    );
    hrow(
        10,
        Justify::Between,
        vec![left, text(&res.cost_estimate, TextSize::Xs, UiTone::Default)],
    )
}

fn inventory_nodes(
    target: &RuntimeTarget,
    inventory: &RuntimeDeploymentInventory,
) -> Vec<UiNode> {
    let mut nodes = vec![inventory_header(target, inventory)];
    if let Some(endpoint) = inventory.endpoint.as_deref().filter(|s| !s.is_empty()) {
        nodes.push(UiNode::KeyValue {
            key: "Endpoint".to_owned(),
            value: endpoint.to_owned(),
        });
    }
    if !inventory.resources.is_empty() {
        let rows = inventory.resources.iter().map(deployed_resource_row).collect();
        nodes.push(boxed(card_style(), rows));
    }
    if let Some(note) = inventory.note.as_deref().filter(|s| !s.is_empty()) {
        nodes.push(text(note, TextSize::Xs, UiTone::Muted));
    }
    nodes
}

fn inventory_header(target: &RuntimeTarget, inventory: &RuntimeDeploymentInventory) -> UiNode {
    let active_tone = if inventory.active_instances > 0 {
        UiTone::Success
    } else {
        UiTone::Muted
    };
    let stats = hrow(
        8,
        Justify::Start,
        vec![
            bold("Deployed", TextSize::Xs, UiTone::Default),
            badge(format!("{} active", inventory.active_instances), active_tone),
            badge(format!("{} standby", inventory.standby_instances), UiTone::Muted),
        ],
    );
    let mut actions = Vec::new();
    if let Some(btn) = update_action_btn(target, inventory) {
        actions.push(btn);
    }
    if let Some(sleep_act) = inventory.sleep_all_action.as_deref()
        && inventory.active_instances > 0
    {
        actions.push(runtime_proxy_btn(
            target,
            RtBtn {
                id: format!("compute-rt-sleep-{}", target.id),
                label: "Sleep",
                icon: Some("moon"),
                variant: ButtonVariant::Ghost,
                action_id: sleep_act,
            },
        ));
    }
    if let Some(refresh_act) = inventory.refresh_action.as_deref() {
        actions.push(runtime_proxy_btn(
            target,
            RtBtn {
                id: format!("compute-rt-refresh-{}", target.id),
                label: "Refresh",
                icon: Some("refresh-cw"),
                variant: ButtonVariant::Ghost,
                action_id: refresh_act,
            },
        ));
    }
    hrow(8, Justify::Between, vec![stats, hrow(4, Justify::End, actions)])
}

fn update_action_btn(
    target: &RuntimeTarget,
    inventory: &RuntimeDeploymentInventory,
) -> Option<UiNode> {
    let update_act = inventory.update_action.as_deref()?;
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
    Some(runtime_proxy_btn(
        target,
        RtBtn {
            id: format!("compute-rt-update-{}", target.id),
            label,
            icon: Some("upload"),
            variant,
            action_id: update_act,
        },
    ))
}

fn deployed_resource_row(res: &RuntimeDeployedResource) -> UiNode {
    let tone = match res.tone.as_str() {
        "success" => UiTone::Success,
        "warning" => UiTone::Warning,
        "danger" => UiTone::Danger,
        "accent" => UiTone::Accent,
        _ => UiTone::Muted,
    };
    let mut info = vec![hrow(
        6,
        Justify::Start,
        vec![
            UiNode::StatusDot { tone, size: Some(6) },
            badge(&res.kind, UiTone::Muted),
            bold(&res.name, TextSize::Xs, UiTone::Default),
        ],
    )];
    if let Some(detail) = res.detail.as_deref().filter(|s| !s.is_empty()) {
        info.push(text(detail, TextSize::Xs, UiTone::Muted));
    }
    hrow(
        10,
        Justify::Between,
        vec![vcol(2, info), badge(&res.status, tone)],
    )
}

struct RtBtn<'a> {
    id: String,
    label: &'a str,
    icon: Option<&'a str>,
    variant: ButtonVariant,
    action_id: &'a str,
}

fn runtime_proxy_btn(target: &RuntimeTarget, spec: RtBtn<'_>) -> UiNode {
    let mut btn = Btn::ui(spec.id, "run_provider_action")
        .label(spec.label)
        .variant(spec.variant)
        .payload(json!({
            "service": target.service,
            "plugin_id": target.plugin_id,
            "action_id": spec.action_id,
            "payload": Value::Null,
        }));
    if let Some(ic) = spec.icon {
        btn = btn.icon(ic);
    }
    btn.build()
}

fn card_style() -> NodeStyle {
    NodeStyle {
        axis: Axis::Vertical,
        gap: Some(8),
        padding_x: Some(12),
        padding_y: Some(10),
        bg: Some(SurfaceBg::Card),
        border: Some(BorderSide::All),
        radius: Some(8),
        ..NodeStyle::default()
    }
}
