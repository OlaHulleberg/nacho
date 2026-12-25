use nacho_contracts::decision::{
    DecisionInput, DecisionOption, DecisionStatus, DecisionStep, DecisionStepAnswer,
};
use nacho_contracts::ui::{ActionPreview, ButtonVariant};

use super::*;

pub(super) fn content(
    record: &DecisionRecord,
    steps: &[DecisionStep],
    submit: Option<&str>,
) -> Option<(Vec<UiNode>, UiNode)> {
    let step = steps.get(record.step as usize)?;
    let current = record.step as usize + 1;
    let progress = (steps.len() > 1).then(|| progress(current, steps.len()));
    let mut body = vec![header(&record.request, progress)];
    body.extend(warning(&record.request));
    let answer = record.answers.iter().find(|a| a.step_id == step.id);
    let count = answer.map_or(0, |a| a.selected.len());
    let (hint, ready) = requirements(&step.input, count);
    let ready = ready || resolve::uses_text(step, answer);
    let description = match (step.description.trim(), &step.input) {
        ("", _) => hint,
        (copy, DecisionInput::SingleChoice { .. }) => copy.to_owned(),
        (copy, _) => format!("{copy}  ·  {hint}"),
    };
    let prompt = column(
        4,
        vec![
            heading(&step.title),
            text(&description, TextSize::Sm, UiTone::Muted),
        ],
    );
    body.push(boxed(
        NodeStyle {
            key: Some(format!("decision-step-{}-{}", record.id, step.id)),
            gap: Some(12),
            animation: Some(enter(AnimationKind::SlideDown, 150)),
            ..Default::default()
        },
        vec![prompt, input(record, step, answer)],
    ));
    let label = if current == steps.len() {
        submit
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Submit")
    } else {
        "Continue"
    };
    Some((body, footer(record, step, ready, label)))
}

fn progress(current: usize, total: usize) -> UiNode {
    let mut items = vec![text(
        &format!("Step {current} of {total}"),
        TextSize::Xs,
        UiTone::Muted,
    )];
    if total <= 6 {
        let bars = (1..=total)
            .map(|i| {
                boxed(
                    NodeStyle {
                        width: Some(14),
                        height: Some(4),
                        radius: Some(2),
                        bg: Some(if i <= current {
                            SurfaceBg::Accent
                        } else {
                            SurfaceBg::Hover
                        }),
                        ..Default::default()
                    },
                    Vec::new(),
                )
            })
            .collect();
        items.push(line(3, bars));
    }
    line(8, items)
}

fn input(
    record: &DecisionRecord,
    step: &DecisionStep,
    answer: Option<&DecisionStepAnswer>,
) -> UiNode {
    match &step.input {
        DecisionInput::SingleChoice { options, .. }
        | DecisionInput::MultiChoice { options, .. } => {
            let selected = answer.map_or(&[][..], |a| a.selected.as_slice());
            let mut choices: Vec<_> = options
                .iter()
                .map(|option| choice(record, step, option, selected))
                .collect();
            if matches!(
                step.input,
                DecisionInput::SingleChoice {
                    allow_text: true,
                    ..
                }
            ) {
                let other = DecisionOption {
                    id: String::new(),
                    label: "Other".to_owned(),
                    description: String::new(),
                    icon: None,
                };
                let active = resolve::uses_text(step, answer);
                let custom = [String::new()];
                choices.push(choice(
                    record,
                    step,
                    &other,
                    if active { &custom } else { selected },
                ));
                if active {
                    choices.push(text_input(record, step, answer, None, None));
                }
            }
            if choices.len() > 4 {
                bounded_list(
                    format!("decision-options-{}-{}", record.id, step.id),
                    164,
                    4,
                    choices,
                )
            } else {
                column(4, choices)
            }
        }
        DecisionInput::Text {
            placeholder,
            default_value,
            ..
        } => text_input(
            record,
            step,
            answer,
            placeholder.as_deref(),
            default_value.clone(),
        ),
    }
}

fn text_input(
    record: &DecisionRecord,
    step: &DecisionStep,
    answer: Option<&DecisionStepAnswer>,
    placeholder: Option<&str>,
    default_value: Option<String>,
) -> UiNode {
    UiNode::TextInput {
        field_id: resolve::step_field_id(&record.id, &step.id),
        placeholder: placeholder.unwrap_or("Type your answer").to_owned(),
        value: answer
            .map_or(default_value, |a| a.text.clone())
            .unwrap_or_default(),
        icon: Some("pencil".to_owned()),
        shortcut_hint: None,
        masked: false,
        service: services::DECISIONS.to_owned(),
        plugin_id: ID.to_owned(),
        submit_action: Some(format!("submit_text:{}", record.id)),
    }
}

fn choice(
    record: &DecisionRecord,
    step: &DecisionStep,
    option: &DecisionOption,
    selected: &[String],
) -> UiNode {
    let checked = selected.contains(&option.id);
    let multi = matches!(step.input, DecisionInput::MultiChoice { .. });
    let disabled = record.status == DecisionStatus::Dispatching
        || (!checked
            && matches!(step.input, DecisionInput::MultiChoice { max: Some(max), .. } if selected.len() >= max as usize));
    let children = choice_content(option, multi, checked);
    let mut style = NodeStyle {
        axis: Axis::Horizontal,
        align: Some(Align::Center),
        gap: Some(10),
        padding_x: Some(12),
        padding_y: Some(10),
        radius: Some(9),
        bg: Some(if checked {
            SurfaceBg::AccentSoft
        } else {
            SurfaceBg::Code
        }),
        opacity: disabled.then_some(65),
        ..Default::default()
    };
    if disabled {
        return boxed(style, children);
    }
    let alternate = NodeStyle {
        bg: Some(if checked {
            SurfaceBg::Code
        } else {
            SurfaceBg::AccentSoft
        }),
        ..style.clone()
    };
    style.action_preview = Some(Box::new(ActionPreview::Choice {
        group: (!multi).then(|| format!("decision-{}-{}", record.id, step.id)),
        alternate: boxed(alternate, choice_content(option, multi, !checked)),
    }));
    UiNode::Clickable {
        id: format!("decision-option-{}-{}-{}", record.id, step.id, option.id),
        style,
        active: checked,
        service: services::DECISIONS.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "select_option".to_owned(),
        payload: json!({ "request_id": record.id, "step_id": step.id, "option_id": option.id }),
        children,
        context_menu: Vec::new(),
    }
}

fn footer(record: &DecisionRecord, step: &DecisionStep, ready: bool, label: &str) -> UiNode {
    let mut actions = Vec::new();
    if record.step > 0 {
        actions.push(button(record, step, "Back", "previous_step", true));
    }
    actions.push(button(record, step, label, "next_step", ready));
    let mut children = vec![context(record)];
    if resolve::can_dismiss_question(record) {
        children.push(decline_button(record));
    }
    children.push(line(6, actions));
    boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            gap: Some(6),
            align: Some(Align::Start),
            ..Default::default()
        },
        children,
    )
}

fn decline_button(record: &DecisionRecord) -> UiNode {
    UiNode::ActionButton {
        id: format!("decision-decline-{}", record.id),
        label: Some("Decline".to_owned()),
        icon: None,
        tooltip: None,
        variant: ButtonVariant::Ghost,
        service: services::DECISIONS.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "resolve".to_owned(),
        payload: json!({ "request_id": record.id, "action_id": "decline" }),
        field_ids: Vec::new(),
        disabled: record.status == DecisionStatus::Dispatching,
        loading: false,
    }
}

fn requirements(input: &DecisionInput, count: usize) -> (String, bool) {
    match input {
        DecisionInput::SingleChoice { .. } => ("Choose one".to_owned(), count == 1),
        DecisionInput::MultiChoice {
            min, max, required, ..
        } => {
            let low = min.unwrap_or_default().max(u32::from(*required));
            let range = match (low, max) {
                (0, None) => "Optional".to_owned(),
                (0, Some(high)) => format!("Up to {high}"),
                (low, Some(high)) if low == *high => format!("Choose {low}"),
                (low, Some(high)) => format!("Choose {low}–{high}"),
                (low, None) => format!("At least {low}"),
            };
            let ready = count >= low as usize && max.is_none_or(|high| count <= high as usize);
            (format!("{range} · {count} selected"), ready)
        }
        DecisionInput::Text {
            required,
            max_length,
            ..
        } => {
            let mut hint = if *required { "Required" } else { "Optional" }.to_owned();
            if let Some(limit) = max_length {
                hint.push_str(&format!(" · {limit} characters max"));
            }
            (hint, true)
        }
    }
}

fn context(record: &DecisionRecord) -> UiNode {
    let req = &record.request;
    let mut children: Vec<_> = [&req.summary, &req.detail]
        .into_iter()
        .filter(|s| !s.trim().is_empty())
        .map(|s| text(s, TextSize::Sm, UiTone::Default))
        .collect();
    if let Some(thread) = thread(req) {
        children.push(text(thread, TextSize::Xs, UiTone::Muted));
    }
    if children.is_empty() {
        return UiNode::Spacer;
    }
    boxed(
        NodeStyle {
            flex_grow: Some(1),
            padding_y: Some(3),
            ..Default::default()
        },
        vec![UiNode::Collapsible {
            id: format!("decision-context-{}", record.id),
            title: "More context".to_owned(),
            subtitle: None,
            trailing: None,
            icon: None,
            tone: UiTone::Muted,
            default_open: false,
            live: false,
            children,
        }],
    )
}

fn button(
    record: &DecisionRecord,
    step: &DecisionStep,
    label: &str,
    action: &str,
    ready: bool,
) -> UiNode {
    let next = action == "next_step";
    let busy = record.status == DecisionStatus::Dispatching;
    let answer = record.answers.iter().find(|a| a.step_id == step.id);
    let field_ids = if next && resolve::uses_text(step, answer) {
        vec![resolve::step_field_id(&record.id, &step.id)]
    } else {
        Vec::new()
    };
    UiNode::ActionButton {
        id: format!(
            "decision-{}-{}",
            if next { "next" } else { "back" },
            record.id
        ),
        label: Some(label.to_owned()),
        icon: None,
        tooltip: None,
        variant: if next && ready {
            ButtonVariant::Primary
        } else if next {
            ButtonVariant::Secondary
        } else {
            ButtonVariant::Ghost
        },
        service: services::DECISIONS.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: action.to_owned(),
        payload: json!({ "request_id": record.id, "step_id": step.id }),
        field_ids,
        disabled: busy || !ready,
        loading: busy && next,
    }
}

fn choice_content(option: &DecisionOption, multi: bool, checked: bool) -> Vec<UiNode> {
    let mark = match (multi, checked) {
        (false, false) => "circle",
        (false, true) => "circle-dot",
        (true, false) => "square",
        (true, true) => "square-check",
    };
    let tone = if checked {
        UiTone::Accent
    } else {
        UiTone::Muted
    };
    let mut children = vec![icon(mark, 17, tone)];
    if let Some(name) = option
        .icon
        .as_deref()
        .filter(|name| !name.trim().is_empty())
    {
        children.push(icon(name, 16, tone));
    }
    let mut copy = vec![label(
        &option.label,
        TextSize::Sm,
        UiTone::Default,
        FontWeightSpec::Medium,
    )];
    if !option.description.trim().is_empty() {
        copy.push(text(&option.description, TextSize::Xs, UiTone::Muted));
    }
    children.push(grow(copy));
    children
}
