use super::*;
use nacho_contracts::runtime::{RuntimeReadiness, RuntimeTarget};

pub(super) mod disconnect;
mod inventory;
mod review;

pub(super) async fn runtimes_section(host: &impl Host, list: &ListRuntimesRes) -> UiNode {
    let mut rows = Vec::new();
    for target in &list.runtimes {
        if !rows.is_empty() {
            rows.push(UiNode::Divider);
        }
        rows.push(header(target, list));
        if let Some(plan) = &target.deploy_plan {
            rows.push(UiNode::Divider);
            rows.push(review::panel(target, plan));
        } else if target.readiness == RuntimeReadiness::Ready
            && let Some(inv) = &target.inventory
        {
            rows.push(inventory::details(target, inv));
        }
    }
    let mut children = vec![
        section_title("Runtimes", "Choose where new threads run."),
        nodes::boxed(settings_group_style(), rows),
    ];
    children.extend(disconnect::modal(host, list).await);
    UiNode::Column { gap: 16, children }
}

fn header(target: &RuntimeTarget, list: &ListRuntimesRes) -> UiNode {
    let title = nodes::justify_row(
        6,
        Justify::Start,
        vec![
            UiNode::StatusDot {
                tone: runtime_tone(target),
                size: Some(6),
            },
            nodes::bold(&target.label, TextSize::Sm, UiTone::Default),
        ],
    );
    let info = growing(vec![title, caption(description(target))]);
    let mut children = vec![nodes::icon(runtime::icon(target), 16, UiTone::Muted), info];
    if target.deploy_plan.is_none() {
        children.push(runtime_action(target, list));
    }
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            gap: Some(12),
            padding_x: Some(16),
            padding_y: Some(12),
            ..Default::default()
        },
        children,
    )
}

fn growing(children: Vec<UiNode>) -> UiNode {
    nodes::boxed(
        NodeStyle {
            gap: Some(2),
            flex_grow: Some(1),
            ..Default::default()
        },
        children,
    )
}

fn caption(value: &str) -> UiNode {
    let mut text = nodes::text(value, TextSize::Xs, UiTone::Muted);
    if let UiNode::RichText { truncate, .. } = &mut text {
        *truncate = true;
    }
    text
}

fn description(target: &RuntimeTarget) -> &str {
    target
        .status_detail
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&target.description)
}

fn runtime_tone(target: &RuntimeTarget) -> UiTone {
    match target.readiness {
        RuntimeReadiness::Ready => target
            .inventory
            .as_ref()
            .and_then(inventory::update)
            .map_or(UiTone::Success, |(_, tone)| tone),
        RuntimeReadiness::Error => UiTone::Danger,
        RuntimeReadiness::NeedsAuth => UiTone::Muted,
        RuntimeReadiness::SettingUp => UiTone::Warning,
    }
}

fn runtime_action(target: &RuntimeTarget, list: &ListRuntimesRes) -> UiNode {
    match target.readiness {
        RuntimeReadiness::Ready => ready_action(target, list),
        RuntimeReadiness::SettingUp => nodes::badge("Setting up…", UiTone::Muted),
        _ => match target.connect_action.as_deref() {
            Some(action) => Action::new(
                &format!("runtime-connect-{}", target.id),
                &target.service,
                action,
            )
            .plugin_id(&target.plugin_id)
            .label(target.connect_label.as_deref().unwrap_or("Connect"))
            .variant(ButtonVariant::Primary)
            .build(),
            None => nodes::badge(
                if target.readiness == RuntimeReadiness::NeedsAuth {
                    "Sign-in required"
                } else {
                    "Unavailable"
                },
                runtime_tone(target),
            ),
        },
    }
}

fn ready_action(target: &RuntimeTarget, list: &ListRuntimesRes) -> UiNode {
    let mut actions = vec![];
    if target.id != list.default_runtime_id {
        actions.push(
            Action::new(
                &format!("runtime-default-{}", target.id),
                SERVICE,
                "set_default_runtime",
            )
            .label("Use as default")
            .variant(ButtonVariant::Secondary)
            .payload(json!({"runtime_id":target.id}))
            .build(),
        );
    } else if list.runtimes.len() > 1 {
        actions.push(nodes::badge("Default", UiTone::Accent));
    }
    if target.inventory.is_none() {
        actions.extend(disconnect::trigger(target));
    }
    nodes::justify_row(8, Justify::End, actions)
}
