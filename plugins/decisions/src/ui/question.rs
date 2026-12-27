use nacho_contracts::decision::{
    DecisionInput, DecisionOption, DecisionStatus, DecisionStep, DecisionStepAnswer,
};
use nacho_contracts::ui::{
    ActionPreview, ButtonVariant, FormInput, FormOption, FormPage, LocalForm, UiActionTarget,
};

use super::*;

pub(super) fn form(
    record: &DecisionRecord,
    steps: &[DecisionStep],
    submit: Option<&str>,
    style: &mut NodeStyle,
) -> Option<Vec<UiNode>> {
    let initial = record.step as usize;
    let mut pages: Vec<_> = steps
        .iter()
        .enumerate()
        .map(|(i, step)| FormPage {
            id: step.id.clone(),
            input: form_input(record, step),
            children: card_parts(content(record, step, i + 1, steps.len(), submit)),
        })
        .collect();
    let children = std::mem::take(&mut pages.get_mut(initial)?.children);
    if record.status == DecisionStatus::Pending {
        let submit = UiActionTarget {
            service: services::DECISIONS.to_owned(),
            plugin_id: ID.to_owned(),
            action_id: "resolve".to_owned(),
            payload: json!({ "request_id": record.id }),
        };
        style.local_form = Some(Box::new(LocalForm {
            next_id: format!("decision-next-{}", record.id),
            back_id: format!("decision-back-{}", record.id),
            submit,
            initial,
            pages,
        }));
    }
    Some(children)
}

fn form_input(record: &DecisionRecord, step: &DecisionStep) -> FormInput {
    let answer = record.answers.iter().find(|a| a.step_id == step.id);
    let (options, multiple, min, max) = match &step.input {
        DecisionInput::Text {
            required,
            max_length,
            default_value,
            ..
        } => {
            return FormInput::Text {
                field_id: resolve::step_field_id(&record.id, &step.id),
                value: text_value(answer, default_value),
                required: *required,
                max_length: *max_length,
            };
        }
        DecisionInput::SingleChoice { options, .. } => (options, false, 1, Some(1)),
        DecisionInput::MultiChoice {
            options,
            min,
            max,
            required,
        } => (
            options,
            true,
            min.unwrap_or_default().max(u32::from(*required)),
            *max,
        ),
    };
    FormInput::Choice {
        multiple,
        min,
        max,
        count_key: multiple.then(|| count_key(record, step)),
        options: form_options(record, step, answer, options),
    }
}

fn form_options(
    record: &DecisionRecord,
    step: &DecisionStep,
    answer: Option<&DecisionStepAnswer>,
    options: &[DecisionOption],
) -> Vec<FormOption> {
    let mut items: Vec<_> = options
        .iter()
        .map(|o| FormOption {
            id: option_id(record, step, o),
            value: o.id.clone(),
            selected: answer.is_some_and(|a| a.selected.contains(&o.id)),
            text_input: None,
        })
        .collect();
    if matches!(
        step.input,
        DecisionInput::SingleChoice {
            allow_text: true,
            ..
        }
    ) {
        items.push(FormOption {
            id: option_id(record, step, &other_option()),
            value: String::new(),
            selected: resolve::uses_text(step, answer),
            text_input: Some(Box::new(text_input(record, step, answer, None, &None))),
        });
    }
    items
}

fn other_option() -> DecisionOption {
    DecisionOption {
        id: String::new(),
        label: "Other".to_owned(),
        description: String::new(),
        icon: None,
    }
}

fn text_value(answer: Option<&DecisionStepAnswer>, default: &Option<String>) -> String {
    answer
        .map_or_else(|| default.clone(), |a| a.text.clone())
        .unwrap_or_default()
}

fn option_id(record: &DecisionRecord, step: &DecisionStep, option: &DecisionOption) -> String {
    format!("decision-option-{}-{}-{}", record.id, step.id, option.id)
}

fn count_key(record: &DecisionRecord, step: &DecisionStep) -> String {
    format!("decision-count-{}-{}", record.id, step.id)
}

fn content(
    record: &DecisionRecord,
    step: &DecisionStep,
    current: usize,
    total: usize,
    submit: Option<&str>,
) -> (Vec<UiNode>, UiNode) {
    let progress = (total > 1).then(|| progress(current, total));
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
    let mut details = text(&description, TextSize::Sm, UiTone::Muted);
    if matches!(step.input, DecisionInput::MultiChoice { .. }) {
        let counter = boxed(
            NodeStyle {
                key: Some(count_key(record, step)),
                ..Default::default()
            },
            vec![text(
                &format!("{count} selected"),
                TextSize::Sm,
                UiTone::Muted,
            )],
        );
        details = line(6, vec![details, counter]);
    }
    let prompt = column(4, vec![heading(&step.title), details]);
    body.push(boxed(
        NodeStyle {
            key: Some(format!("decision-step-{}-{}", record.id, step.id)),
            gap: Some(12),
            animation: Some(enter(AnimationKind::SlideDown, 150)),
            ..Default::default()
        },
        vec![prompt, input(record, step, answer)],
    ));
    let label = if current == total {
        submit
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Submit")
    } else {
        "Continue"
    };
    (body, footer(record, step, ready, label, current > 1))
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
                let other = other_option();
                let active = resolve::uses_text(step, answer);
                let custom = [String::new()];
                choices.push(choice(
                    record,
                    step,
                    &other,
                    if active { &custom } else { selected },
                ));
                if active {
                    choices.push(text_input(record, step, answer, None, &None));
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
        } => text_input(record, step, answer, placeholder.as_deref(), default_value),
    }
}

fn text_input(
    record: &DecisionRecord,
    step: &DecisionStep,
    answer: Option<&DecisionStepAnswer>,
    placeholder: Option<&str>,
    default_value: &Option<String>,
) -> UiNode {
    UiNode::TextInput {
        field_id: resolve::step_field_id(&record.id, &step.id),
        placeholder: placeholder.unwrap_or("Type your answer").to_owned(),
        value: text_value(answer, default_value),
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
    if record.status == DecisionStatus::Dispatching {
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
        id: option_id(record, step, option),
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

fn footer(
    record: &DecisionRecord,
    step: &DecisionStep,
    ready: bool,
    label: &str,
    back: bool,
) -> UiNode {
    let mut actions = Vec::new();
    if back {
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
        hold_menu: Vec::new(),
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
            (format!("{range} ·"), ready)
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
        hold_menu: Vec::new(),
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
