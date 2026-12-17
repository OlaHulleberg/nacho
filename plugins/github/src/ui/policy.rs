use nacho_contracts::ui::{DropdownItem, DropdownTriggerStyle, MenuDivider, MenuPlacement};

use super::*;

pub(super) fn group(policy: WritePolicy, pending: usize) -> UiNode {
    let (_, description, _) = write_policy_meta(policy);
    let policy_row = identity(
        "shield",
        "Write access",
        description,
        boxed(
            NodeStyle {
                width: Some(176),
                ..Default::default()
            },
            vec![write_policy_dropdown(policy)],
        ),
    );
    let mut rows = vec![policy_row];
    if pending > 0 {
        let plural = if pending == 1 { "" } else { "s" };
        let label = format!("{pending} pending write approval{plural}");
        rows.push(UiNode::Divider);
        rows.push(inset(vec![line(vec![
            icon("clock", UiTone::Muted),
            grow(vec![
                text(&label, TextSize::Sm, UiTone::Default),
                text(
                    "Open a request in For you to review it in its thread.",
                    TextSize::Xs,
                    UiTone::Muted,
                ),
            ]),
        ])]));
    }
    section(rows)
}

fn write_policy_meta(policy: WritePolicy) -> (&'static str, &'static str, &'static str) {
    match policy {
        WritePolicy::FullAccess => (
            "Full access",
            "Allow all GitHub writes without prompts.",
            "shield-off",
        ),
        WritePolicy::Ask => (
            "Ask before writing",
            "Require approval before GitHub writes.",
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
