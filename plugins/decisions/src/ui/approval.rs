use nacho_contracts::decision::{DecisionAction, DecisionActionStyle, DecisionStatus};
use nacho_contracts::ui::ButtonVariant;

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
        id: format!("decision-{}-{}", record.id, action.id),
        label: Some(action.label.clone()),
        icon: action.icon.clone(),
        tooltip: None,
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
