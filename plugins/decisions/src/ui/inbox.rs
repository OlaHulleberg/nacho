use nacho_contracts::ui::LayoutTransition;

use super::*;

pub(super) fn list(records: &[DecisionRecord], selected: Option<&str>) -> UiNode {
    let heading = boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            gap: Some(8),
            padding_x: Some(10),
            padding_y: Some(6),
            ..Default::default()
        },
        vec![
            label(
                "For you",
                TextSize::Sm,
                UiTone::Default,
                FontWeightSpec::Semibold,
            ),
            UiNode::Badge {
                label: records.len().to_string(),
                tone: UiTone::Accent,
            },
        ],
    );
    let items = records.iter().map(|r| item(r, selected)).collect();
    boxed(
        NodeStyle {
            key: Some("decision-inbox".to_owned()),
            padding_x: Some(8),
            padding_y: Some(4),
            gap: Some(4),
            animation: Some(enter(AnimationKind::FadeIn, 150)),
            ..Default::default()
        },
        vec![
            heading,
            bounded_list("decision-items".to_owned(), 156, 2, items),
            UiNode::Divider,
        ],
    )
}

fn item(record: &DecisionRecord, selected: Option<&str>) -> UiNode {
    let req = &record.request;
    let active = selected.is_some_and(|id| req.root_session_id == id || req.session_id == id);
    let mut lines = vec![single_line(
        title(req),
        TextSize::Sm,
        UiTone::Default,
        active,
    )];
    if let Some(thread) = thread(req).filter(|name| *name != title(req)) {
        lines.push(single_line(thread, TextSize::Xs, UiTone::Muted, false));
    }
    let mut children = vec![
        icon(
            request_icon(req),
            15,
            if active {
                UiTone::Accent
            } else {
                UiTone::Muted
            },
        ),
        grow(lines),
    ];
    if req.warning.as_deref().is_some_and(|s| !s.trim().is_empty()) {
        children.push(icon("triangle-alert", 14, UiTone::Warning));
    } else if let DecisionKind::Questionnaire { steps, .. } = &req.kind
        && steps.len() > 1
    {
        children.push(text(
            &format!("{}/{}", record.step + 1, steps.len()),
            TextSize::Xs,
            UiTone::Muted,
        ));
    }
    UiNode::Clickable {
        id: format!("decision-pending-{}", record.id),
        style: NodeStyle {
            key: Some(format!("decision-item-{}", record.id)),
            layout_transition: Some(Box::new(LayoutTransition {
                duration_ms: 210,
                on_action: None,
            })),
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            gap: Some(8),
            padding_x: Some(10),
            padding_y: Some(7),
            radius: Some(9),
            bg: active.then_some(SurfaceBg::Card),
            ..Default::default()
        },
        active,
        service: UI_SHELL.to_owned(),
        plugin_id: "nacho.ui.shell".to_owned(),
        action_id: "select_session".to_owned(),
        payload: json!({ "session_id": req.root_session_id }),
        children,
        context_menu: Vec::new(),
    }
}

fn title(req: &DecisionRequest) -> &str {
    if let Some(label) = req.inbox_label.as_deref().filter(|s| !s.trim().is_empty()) {
        return label;
    }
    if matches!(req.kind, DecisionKind::Approval { .. }) && !req.summary.trim().is_empty() {
        &req.summary
    } else {
        &req.title
    }
}

fn single_line(value: &str, size: TextSize, tone: UiTone, active: bool) -> UiNode {
    UiNode::RichText {
        value: value.to_owned(),
        size,
        tone,
        bold: active,
        mono: false,
        truncate: true,
        color: None,
        size_px: None,
        weight: None,
    }
}
