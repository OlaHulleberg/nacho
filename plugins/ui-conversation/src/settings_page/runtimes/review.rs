use super::*;
use nacho_contracts::runtime::{RuntimeDeployPlan, RuntimeDeployResource};

pub(super) fn panel(target: &RuntimeTarget, plan: &RuntimeDeployPlan) -> UiNode {
    let mut children = vec![
        nodes::bold(&plan.title, TextSize::Sm, UiTone::Default),
        caption(&plan.summary),
    ];
    for (index, resource) in plan.resources.iter().enumerate() {
        if index > 0 {
            children.push(UiNode::Divider);
        }
        children.push(resource_row(resource));
    }
    if !plan.cost_notes.is_empty() {
        children.push(UiNode::Collapsible {
            id: format!("runtime-cost-notes-{}", target.id),
            title: "Costs and prerequisites".into(),
            subtitle: None,
            trailing: None,
            icon: None,
            tone: UiTone::Muted,
            default_open: false,
            live: false,
            children: plan
                .cost_notes
                .iter()
                .map(|note| nodes::text(note, TextSize::Sm, UiTone::Muted))
                .collect(),
        });
    }
    if !plan.resources.is_empty() || !plan.cost_notes.is_empty() {
        children.push(nodes::text(
            "Deployment may incur charges on your account.",
            TextSize::Xs,
            UiTone::Muted,
        ));
    }
    children.push(actions(target, plan));
    nodes::boxed(
        NodeStyle {
            padding_x: Some(16),
            padding_y: Some(12),
            gap: Some(12),
            ..Default::default()
        },
        children,
    )
}

fn resource_row(resource: &RuntimeDeployResource) -> UiNode {
    let name = nodes::justify_row(
        6,
        Justify::Start,
        vec![
            nodes::bold(&resource.name, TextSize::Xs, UiTone::Default),
            caption(&resource.kind),
        ],
    );
    let estimate = if resource.cost_estimate.trim().is_empty() {
        "Estimate unavailable"
    } else {
        &resource.cost_estimate
    };
    nodes::justify_row(
        8,
        Justify::Between,
        vec![
            growing(vec![
                name,
                nodes::text(&resource.spec, TextSize::Xs, UiTone::Muted),
            ]),
            nodes::text(estimate, TextSize::Xs, UiTone::Muted),
        ],
    )
}

fn actions(target: &RuntimeTarget, plan: &RuntimeDeployPlan) -> UiNode {
    let mut buttons = vec![
        Action::new(
            &format!("runtime-confirm-deploy-{}", target.id),
            &target.service,
            &plan.confirm_action,
        )
        .plugin_id(&target.plugin_id)
        .label(&plan.confirm_label)
        .variant(ButtonVariant::Primary)
        .disabled(target.readiness == RuntimeReadiness::SettingUp)
        .build(),
    ];
    if let Some(action) = &plan.cancel_action {
        buttons.push(
            Action::new(
                &format!("runtime-cancel-deploy-{}", target.id),
                &target.service,
                action,
            )
            .plugin_id(&target.plugin_id)
            .label("Cancel")
            .variant(ButtonVariant::Ghost)
            .build(),
        );
    }
    nodes::justify_row(8, Justify::Start, buttons)
}
