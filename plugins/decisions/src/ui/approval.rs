use nacho_contracts::decision::{DecisionAction, DecisionActionStyle, DecisionStatus};
use nacho_contracts::ui::{
    ButtonVariant, DropdownItem, DropdownTriggerStyle, MenuDivider, MenuPlacement,
};

use super::*;

pub(super) fn content(
    record: &DecisionRecord,
    actions: &[DecisionAction],
) -> (Vec<UiNode>, UiNode) {
    let req = &record.request;
    let busy = (record.status == DecisionStatus::Dispatching).then(|| UiNode::Spinner {
        size: Some(14),
        label: Some("Processing…".to_owned()),
    });
    let mut body = vec![header(req, busy)];
    if !req.summary.trim().is_empty() {
        body.push(heading(&req.summary));
    }
    body.extend(warning(req));
    body.extend(review(record));
    for primary in actions
        .iter()
        .filter(|a| a.style == DecisionActionStyle::Primary)
    {
        if let Some(hint) = &primary.description {
            body.push(text(hint, TextSize::Xs, UiTone::Muted));
        }
    }
    (body, buttons(record, actions))
}

fn review(record: &DecisionRecord) -> Option<UiNode> {
    let req = &record.request;
    let mut rows: Vec<_> = req
        .review
        .iter()
        .enumerate()
        .map(|(i, field)| fact(record, i, &field.label, &field.value))
        .collect();
    if rows.is_empty() && !req.detail.trim().is_empty() {
        rows.push(text(&req.detail, TextSize::Sm, UiTone::Default));
    }
    if let Some(title) = thread(req).filter(|t| !req.review.iter().any(|field| field.value == *t)) {
        rows.push(fact(record, rows.len(), "Thread", title));
    }
    if rows.is_empty() {
        return None;
    }
    let details = UiNode::Collapsible {
        id: format!("decision-details-{}", record.id),
        title: "Review details".to_owned(),
        subtitle: None,
        trailing: None,
        icon: None,
        tone: UiTone::Default,
        default_open: !req.review.is_empty() && req.warning.is_none(),
        live: false,
        children: rows,
    };
    Some(boxed(
        NodeStyle {
            padding_x: Some(6),
            padding_y: Some(6),
            bg: Some(SurfaceBg::Code),
            radius: Some(10),
            ..Default::default()
        },
        vec![details],
    ))
}

fn fact(record: &DecisionRecord, index: usize, label: &str, value: &str) -> UiNode {
    let key = boxed(
        NodeStyle {
            width: Some(76),
            ..Default::default()
        },
        vec![text(label, TextSize::Xs, UiTone::Muted)],
    );
    let value = UiNode::SelectableText {
        id: format!("decision-fact-{}-{index}", record.id),
        value: value.to_owned(),
        size: TextSize::Sm,
        tone: UiTone::Default,
    };
    boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            gap: Some(8),
            ..Default::default()
        },
        vec![key, grow(vec![value])],
    )
}

fn buttons(record: &DecisionRecord, actions: &[DecisionAction]) -> UiNode {
    if actions.iter().any(|a| a.menu_for.is_some()) {
        return split_footer(record, actions);
    }
    let (secondary, main): (Vec<_>, Vec<_>) = actions
        .iter()
        .partition(|a| a.accepted && a.style == DecisionActionStyle::Secondary);
    let mut children: Vec<_> = secondary
        .into_iter()
        .map(|a| approval_button(record, a))
        .collect();
    if !main.is_empty() {
        children.push(UiNode::Spacer);
        children.push(UiNode::Row {
            gap: 8,
            children: main
                .into_iter()
                .map(|a| approval_button(record, a))
                .collect(),
        });
    }
    UiNode::Row { gap: 8, children }
}

fn split_footer(record: &DecisionRecord, actions: &[DecisionAction]) -> UiNode {
    let mut children = Vec::new();
    for action in actions.iter().filter(|a| a.menu_for.is_none()) {
        let items: Vec<_> = actions
            .iter()
            .filter(|item| item.menu_for.as_ref() == Some(&action.id))
            .map(|item| menu_item(record, item))
            .collect();
        let mut button = approval_button(record, action);
        if !items.is_empty() {
            if let UiNode::ActionButton { variant, .. } = &mut button {
                *variant = ButtonVariant::SplitPrimary;
            }
            button = boxed(
                NodeStyle {
                    axis: Axis::Horizontal,
                    gap: Some(0),
                    align: Some(Align::Center),
                    ..Default::default()
                },
                vec![button, split_menu(record, action, items)],
            );
        }
        children.push(button);
    }
    if let Some(index) = actions
        .iter()
        .filter(|a| a.menu_for.is_none())
        .position(|a| a.accepted)
    {
        children.insert(index, UiNode::Spacer);
    }
    UiNode::Row { gap: 8, children }
}

fn split_menu(
    record: &DecisionRecord,
    primary: &DecisionAction,
    items: Vec<DropdownItem>,
) -> UiNode {
    UiNode::Dropdown {
        id: format!("decision-{}-{}-menu", record.id, primary.id),
        label: "More approval options".to_owned(),
        subtitle: None,
        icon: None,
        avatar: None,
        status_tone: None,
        variant: ButtonVariant::SplitMenu,
        trigger_style: DropdownTriggerStyle::Default,
        placement: MenuPlacement::Top,
        search_placeholder: None,
        menu_animation: None,
        items,
        side_panel: None,
        header_action: None,
        rail_actions: Vec::new(),
        on_open_action: None,
    }
}

fn menu_item(record: &DecisionRecord, action: &DecisionAction) -> DropdownItem {
    DropdownItem {
        id: format!("decision-{}-{}", record.id, action.id),
        label: action.label.clone(),
        subtitle: action.description.clone(),
        icon: action.icon.clone(),
        badge: None,
        group: None,
        group_icon: None,
        subgroup: None,
        subgroup_icon: None,
        detail: None,
        divider: MenuDivider::None,
        active: false,
        disabled: record.status == DecisionStatus::Dispatching,
        tone: UiTone::Default,
        service: services::DECISIONS.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "resolve".to_owned(),
        payload: json!({"request_id": record.id, "action_id": action.id}),
        pin: None,
    }
}

fn approval_button(record: &DecisionRecord, action: &DecisionAction) -> UiNode {
    let dispatching = record.status == DecisionStatus::Dispatching;
    let (service, plugin, action_id, payload) = match &action.ui_action {
        Some(target) => (
            target.service.clone(),
            target.plugin_id.clone(),
            target.action_id.clone(),
            target.payload.clone(),
        ),
        None => (
            services::DECISIONS.to_owned(),
            ID.to_owned(),
            "resolve".to_owned(),
            json!({ "request_id": record.id, "action_id": action.id }),
        ),
    };
    UiNode::ActionButton {
        hold_menu: Vec::new(),
        id: format!("decision-{}-{}", record.id, action.id),
        label: Some(action.label.clone()),
        icon: action.icon.clone(),
        tooltip: action.description.clone(),
        variant: action_variant(action.style),
        service,
        plugin_id: plugin,
        action_id,
        payload,
        field_ids: Vec::new(),
        disabled: dispatching,
        loading: false,
    }
}

fn action_variant(style: DecisionActionStyle) -> ButtonVariant {
    match style {
        DecisionActionStyle::Primary => ButtonVariant::Primary,
        DecisionActionStyle::Secondary => ButtonVariant::Secondary,
        DecisionActionStyle::Ghost => ButtonVariant::Ghost,
        DecisionActionStyle::Danger => ButtonVariant::Danger,
    }
}
