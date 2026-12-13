use super::*;
use nacho_contracts::runtime::{RuntimeDeployPlan, RuntimeDeployResource};

pub(super) fn panel(target: &RuntimeTarget, plan: &RuntimeDeployPlan) -> UiNode {
    let mut children = vec![
        nodes::bold(&plan.title, TextSize::Base, UiTone::Default),
        nodes::text(&plan.summary, TextSize::Sm, UiTone::Muted),
    ];
    if !plan.resources.is_empty() {
        let mut rows = Vec::new();
        for resource in &plan.resources {
            if !rows.is_empty() {
                rows.push(UiNode::Divider);
            }
            rows.push(resource_row(resource));
        }
        children.push(nodes::boxed(settings_group_style(), rows));
    }
    if !plan.cost_notes.is_empty() {
        children.push(nodes::bold(
            "Costs and prerequisites",
            TextSize::Sm,
            UiTone::Default,
        ));
        for note in &plan.cost_notes {
            children.push(nodes::text(note, TextSize::Sm, UiTone::Default));
        }
    }
    children.push(UiNode::Divider);
    children.push(nodes::text(
        "Confirming this deployment can incur charges on your account.",
        TextSize::Sm,
        UiTone::Default,
    ));
    children.push(actions(target, plan));
    nodes::boxed(expanded_panel_style(), children)
}

fn resource_row(resource: &RuntimeDeployResource) -> UiNode {
    let mut cost = nodes::text(&resource.cost_estimate, TextSize::Sm, UiTone::Default);
    if resource.cost_estimate.trim().is_empty() {
        cost = nodes::text("Estimate unavailable", TextSize::Sm, UiTone::Warning);
    } else if let UiNode::RichText { mono, .. } = &mut cost {
        *mono = true;
    }
    let estimate = nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            gap: Some(8),
            align: Some(Align::Start),
            ..Default::default()
        },
        vec![
            nodes::boxed(
                NodeStyle {
                    width: Some(60),
                    ..Default::default()
                },
                vec![nodes::text("Estimate", TextSize::Xs, UiTone::Muted)],
            ),
            nodes::boxed(
                NodeStyle {
                    flex_grow: Some(1),
                    ..Default::default()
                },
                vec![cost],
            ),
        ],
    );
    nodes::boxed(
        NodeStyle {
            gap: Some(4),
            padding_x: Some(12),
            padding_y: Some(12),
            ..Default::default()
        },
        vec![
            nodes::bold(
                format!("{} · {}", resource.kind, resource.name),
                TextSize::Sm,
                UiTone::Default,
            ),
            nodes::text(&resource.spec, TextSize::Xs, UiTone::Muted),
            estimate,
        ],
    )
}

pub(super) fn cancel(
    target: &RuntimeTarget,
    plan: &RuntimeDeployPlan,
    location: &str,
) -> Option<UiNode> {
    let action = plan.cancel_action.as_deref()?;
    Some(
        Action::new(
            &format!("runtime-cancel-deploy-{location}-{}", target.id),
            &target.service,
            action,
        )
        .plugin_id(&target.plugin_id)
        .label("Cancel")
        .variant(ButtonVariant::Secondary)
        .build(),
    )
}

fn actions(target: &RuntimeTarget, plan: &RuntimeDeployPlan) -> UiNode {
    let confirm = Action::new(
        &format!("runtime-confirm-deploy-{}", target.id),
        &target.service,
        &plan.confirm_action,
    )
    .plugin_id(&target.plugin_id)
    .label(&plan.confirm_label)
    .variant(ButtonVariant::Primary)
    .disabled(target.readiness == RuntimeReadiness::SettingUp)
    .build();
    let mut buttons = vec![confirm];
    buttons.extend(cancel(target, plan, "footer"));
    nodes::row(8, buttons)
}
