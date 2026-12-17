use nacho_contracts::decision::{
    DecisionAction, DecisionActionStyle, DecisionInput, DecisionKind, DecisionRecord,
    DecisionStatus, DecisionStep, DecisionStepAnswer, ListDecisionsReq,
};
use nacho_contracts::services;
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, NodeStyle, SurfaceBg, TextSize, UiNode, UiSurface,
    UiTone,
};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void, encode};
use crate::manifest::ID;
use crate::resolve;

const UI_SHELL: &str = "service.ui.shell";
const COMPOSER_SLOT: &str = "composer_top";
const SIDEBAR_SLOT: &str = "sidebar_top";
const COMPOSER_SURFACE: &str = "nacho.decisions.card";
const SIDEBAR_SURFACE: &str = "nacho.decisions.inbox";

pub(crate) async fn register<H: Host>(host: &H) {
    for (id, slot) in [
        ("nacho.decisions.card", COMPOSER_SLOT),
        ("nacho.decisions.inbox", SIDEBAR_SLOT),
    ] {
        let provider = json!({
            "id": id,
            "plugin_id": ID,
            "service": services::DECISIONS,
            "slot": slot,
            "priority": 100,
            "scoped_invalidation": true
        });
        let _ = call_void(host, UI_SHELL, "register_slot_provider", &provider).await;
    }
}

pub(crate) async fn unregister<H: Host>(host: &H) {
    let _ = call_void(
        host,
        UI_SHELL,
        "unregister_plugin",
        &json!({ "plugin_id": ID }),
    )
    .await;
}

pub(crate) async fn render<H: Host>(host: &H, input: Value) -> Result<Value, HostError> {
    let slot = input
        .get("slot")
        .and_then(Value::as_str)
        .unwrap_or(COMPOSER_SLOT);
    match slot {
        COMPOSER_SLOT => composer_surface(host).await,
        SIDEBAR_SLOT => sidebar_surface(host).await,
        _ => Ok(Value::Null),
    }
}

fn surface(id: &str, root: UiNode) -> UiSurface {
    UiSurface {
        id: id.to_owned(),
        plugin_id: ID.to_owned(),
        service: services::DECISIONS.to_owned(),
        priority: 100,
        root,
    }
}

async fn composer_surface<H: Host>(host: &H) -> Result<Value, HostError> {
    let selected = selected_session(host).await;
    let listed = resolve::list_records(host, ListDecisionsReq::default()).await?;
    let matching: Vec<DecisionRecord> = listed
        .decisions
        .into_iter()
        .filter(|record| {
            selected.as_deref().is_some_and(|session| {
                record.request.session_id == session || record.request.root_session_id == session
            })
        })
        .collect();
    if matching.is_empty() {
        return Ok(Value::Null);
    }
    let cards: Vec<UiNode> = matching.iter().filter_map(decision_card).collect();
    if cards.is_empty() {
        return Ok(Value::Null);
    }
    encode(&surface(COMPOSER_SURFACE, column(10, cards)))
}

async fn sidebar_surface<H: Host>(host: &H) -> Result<Value, HostError> {
    let listed = resolve::list_records(host, ListDecisionsReq::default()).await?;
    if listed.decisions.is_empty() {
        return Ok(Value::Null);
    }
    let count = listed.decisions.len();
    let mut children = vec![row(
        6,
        vec![text(
            &format!("For you — {count} waiting"),
            TextSize::Xs,
            UiTone::Warning,
        )],
    )];
    for record in listed.decisions.into_iter().take(3) {
        children.push(inbox_item(&record));
    }
    let root = boxed(
        NodeStyle {
            gap: Some(6),
            padding_x: Some(8),
            padding_y: Some(8),
            radius: Some(10),
            bg: Some(SurfaceBg::WarningSoft),
            border: Some(BorderSide::All),
            ..NodeStyle::default()
        },
        children,
    );
    encode(&surface(SIDEBAR_SURFACE, root))
}

fn inbox_item(record: &DecisionRecord) -> UiNode {
    let request = &record.request;
    let title = if request.summary.trim().is_empty() {
        request.title.clone()
    } else {
        request.summary.clone()
    };
    let subtitle = request
        .thread_title
        .clone()
        .or_else(|| (!request.root_session_id.trim().is_empty()).then(|| request.root_session_id.clone()))
        .unwrap_or_else(|| record.request.session_id.clone());
    UiNode::ListItem {
        id: format!("decision-pending-{}", record.id),
        icon: Some(fallback_icon(request.icon.as_deref())),
        title,
        subtitle: Some(subtitle),
        trailing: Some("Review".to_owned()),
        badge: None,
        active: false,
        service: UI_SHELL.to_owned(),
        plugin_id: "nacho.ui.shell".to_owned(),
        action_id: "select_session".to_owned(),
        payload: json!({ "session_id": request.root_session_id }),
    }
}

fn fallback_icon(icon: Option<&str>) -> String {
    icon.filter(|value| !value.trim().is_empty())
        .unwrap_or("message-circle")
        .to_owned()
}

fn decision_card(record: &DecisionRecord) -> Option<UiNode> {
    match &record.request.kind {
        DecisionKind::Approval { .. } => approval_card(record),
        DecisionKind::Questionnaire { steps, .. } => questionnaire_card(record, steps),
    }
}

fn card_shell(record: &DecisionRecord, header_icon: &str, title: &str, children: Vec<UiNode>) -> UiNode {
    let mut all = vec![
        row(
            8,
            vec![
                icon(header_icon, 14, UiTone::Warning),
                bold(title, TextSize::Base, UiTone::Default),
            ],
        ),
    ];
    if !record.request.summary.trim().is_empty() {
        all.push(bold(&record.request.summary, TextSize::Sm, UiTone::Default));
    }
    if !record.request.detail.trim().is_empty()
        && !matches!(record.request.kind, DecisionKind::Approval { .. })
    {
        all.push(text(&record.request.detail, TextSize::Xs, UiTone::Muted));
    }
    if let Some(warning) = record.request.warning.as_deref() {
        all.push(text(warning, TextSize::Xs, UiTone::Danger));
    }
    if let Some(thread) = record
        .request
        .thread_title
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        all.push(text(&format!("Thread {thread}"), TextSize::Xs, UiTone::Muted));
    }
    all.extend(children);
    boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(8),
            padding_x: Some(12),
            padding_y: Some(10),
            radius: Some(12),
            bg: Some(SurfaceBg::Card),
            border: Some(BorderSide::All),
            ..NodeStyle::default()
        },
        all,
    )
}

fn approval_card(record: &DecisionRecord) -> Option<UiNode> {
    let DecisionKind::Approval { actions } = &record.request.kind else {
        return None;
    };
    let mut children = Vec::new();
    if !record.request.detail.trim().is_empty() {
        children.push(UiNode::Collapsible {
            id: format!("decision-details-{}", record.id),
            title: "Review details".to_owned(),
            subtitle: None,
            trailing: None,
            icon: Some("info".to_owned()),
            tone: UiTone::Default,
            default_open: false,
            live: false,
            children: vec![text(&record.request.detail, TextSize::Xs, UiTone::Muted)],
        });
    }
    children.push(approval_actions(record, actions));
    Some(card_shell(
        record,
        &fallback_icon(record.request.icon.as_deref()),
        &record.request.title,
        children,
    ))
}

fn approval_actions(record: &DecisionRecord, actions: &[DecisionAction]) -> UiNode {
    let buttons: Vec<UiNode> = actions
        .iter()
        .map(|action| approval_button(record, action))
        .collect();
    row(8, buttons)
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
        loading: dispatching,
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

fn questionnaire_card(record: &DecisionRecord, steps: &[DecisionStep]) -> Option<UiNode> {
    let step = steps.get(record.step as usize)?;
    let last = record.step as usize + 1 >= steps.len();
    let mut children = Vec::new();
    if steps.len() > 1 {
        children.push(text(
            &format!("Step {} of {}", record.step + 1, steps.len()),
            TextSize::Xs,
            UiTone::Muted,
        ));
    }
    children.push(bold(&step.title, TextSize::Sm, UiTone::Default));
    if !step.description.trim().is_empty() {
        children.push(text(&step.description, TextSize::Xs, UiTone::Muted));
    }
    children.extend(step_input_nodes(record, step));
    children.push(next_button_row(record, step, last));
    Some(card_shell(
        record,
        &fallback_icon(record.request.icon.as_deref()),
        &record.request.title,
        children,
    ))
}

fn step_input_nodes(record: &DecisionRecord, step: &DecisionStep) -> Vec<UiNode> {
    match &step.input {
        DecisionInput::SingleChoice { options } | DecisionInput::MultiChoice { options, .. } => {
            options
                .iter()
                .map(|option| option_row(record, step, option))
                .collect()
        }
        DecisionInput::Text {
            placeholder,
            default_value,
            ..
        } => vec![text_input_node(record, step, placeholder.as_deref(), default_value.as_deref())],
    }
}

fn option_row(
    record: &DecisionRecord,
    step: &DecisionStep,
    option: &nacho_contracts::decision::DecisionOption,
) -> UiNode {
    let selected = draft_answer(record, &step.id)
        .is_some_and(|answer| answer.selected.iter().any(|id| id == &option.id));
    let mut label_children = vec![bold(&option.label, TextSize::Sm, UiTone::Default)];
    if !option.description.trim().is_empty() {
        label_children.push(text(&option.description, TextSize::Xs, UiTone::Muted));
    }
    UiNode::Clickable {
        id: format!("decision-option-{}-{}-{}", record.id, step.id, option.id),
        style: NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            gap: Some(10),
            padding_x: Some(10),
            padding_y: Some(8),
            radius: Some(8),
            border: Some(BorderSide::All),
            bg: Some(if selected { SurfaceBg::AccentSoft } else { SurfaceBg::Transparent }),
            ..NodeStyle::default()
        },
        active: selected,
        service: services::DECISIONS.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "select_option".to_owned(),
        payload: json!({
            "request_id": record.id,
            "step_id": step.id,
            "option_id": option.id
        }),
        children: vec![
            icon(if selected { "circle-check" } else { "circle" }, 14, if selected { UiTone::Default } else { UiTone::Muted }),
            column(2, label_children),
        ],
        context_menu: Vec::new(),
    }
}

fn text_input_node(
    record: &DecisionRecord,
    step: &DecisionStep,
    placeholder: Option<&str>,
    default_value: Option<&str>,
) -> UiNode {
    UiNode::TextInput {
        field_id: resolve::step_field_id(&record.id, &step.id),
        placeholder: placeholder.unwrap_or("Type your answer").to_owned(),
        value: default_value.unwrap_or_default().to_owned(),
        icon: Some("message-square".to_owned()),
        shortcut_hint: None,
        masked: false,
        service: services::DECISIONS.to_owned(),
        plugin_id: ID.to_owned(),
        submit_action: None,
    }
}

fn next_button_row(record: &DecisionRecord, step: &DecisionStep, last: bool) -> UiNode {
    let label = if last {
        steps_submit_label(&record.request.kind)
    } else {
        "Continue".to_owned()
    };
    let field_ids = match &step.input {
        DecisionInput::Text { .. } => vec![resolve::step_field_id(&record.id, &step.id)],
        _ => Vec::new(),
    };
    let disabled = record.status == DecisionStatus::Dispatching || !step_ready(record, step);
    let button = UiNode::ActionButton {
        id: format!("decision-next-{}", record.id),
        label: Some(label),
        icon: None,
        tooltip: None,
        variant: ButtonVariant::Primary,
        service: services::DECISIONS.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "next_step".to_owned(),
        payload: json!({ "request_id": record.id, "step_id": step.id }),
        field_ids,
        disabled,
        loading: record.status == DecisionStatus::Dispatching,
    };
    row(8, vec![button])
}

fn steps_submit_label(kind: &DecisionKind) -> String {
    let DecisionKind::Questionnaire { submit_label, .. } = kind else {
        return "Submit".to_owned();
    };
    submit_label
        .as_deref()
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .unwrap_or("Submit")
        .to_owned()
}

fn step_ready(record: &DecisionRecord, step: &DecisionStep) -> bool {
    let selected = draft_answer(record, &step.id)
        .map(|answer| answer.selected.len())
        .unwrap_or_default();
    match &step.input {
        DecisionInput::SingleChoice { .. } => selected == 1,
        DecisionInput::MultiChoice {
            required,
            min,
            max,
            ..
        } => {
            if *required && selected == 0 {
                return false;
            }
            if let Some(min) = *min
                && selected < min as usize
            {
                return false;
            }
            if let Some(max) = *max
                && selected > max as usize
            {
                return false;
            }
            true
        }
        DecisionInput::Text { .. } => true,
    }
}

fn draft_answer<'a>(record: &'a DecisionRecord, step_id: &str) -> Option<&'a DecisionStepAnswer> {
    record.answers.iter().find(|answer| answer.step_id == step_id)
}

async fn selected_session<H: Host>(host: &H) -> Option<String> {
    let value = call_json::<_, _, Value>(host, UI_SHELL, "get_state", &Value::Null)
        .await
        .ok()?;
    value
        .get("selected_session_id")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn boxed(style: NodeStyle, children: Vec<UiNode>) -> UiNode {
    UiNode::Box { style, children }
}

fn column(gap: u16, children: Vec<UiNode>) -> UiNode {
    UiNode::Column { gap, children }
}

fn row(gap: u16, children: Vec<UiNode>) -> UiNode {
    UiNode::Row { gap, children }
}

fn text(value: &str, size: TextSize, tone: UiTone) -> UiNode {
    UiNode::RichText {
        value: value.to_owned(),
        size,
        tone,
        bold: false,
        mono: false,
        truncate: false,
        color: None,
        size_px: None,
        weight: None,
    }
}

fn bold(value: &str, size: TextSize, tone: UiTone) -> UiNode {
    UiNode::RichText {
        value: value.to_owned(),
        size,
        tone,
        bold: true,
        mono: false,
        truncate: false,
        color: None,
        size_px: None,
        weight: None,
    }
}

fn icon(name: &str, size: u16, tone: UiTone) -> UiNode {
    UiNode::Icon {
        name: name.to_owned(),
        size: Some(size),
        tone,
        color: None,
    }
}
