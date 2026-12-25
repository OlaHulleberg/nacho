mod approval;
mod inbox;
mod question;

use nacho_contracts::decision::{DecisionKind, DecisionRecord, DecisionRequest, ListDecisionsReq};
use nacho_contracts::services;
use nacho_contracts::ui::{
    ActionMatch, Align, AnimationEasing, AnimationKind, AnimationSpec, Axis, BorderSide, ExitKind,
    ExitMotion, FontWeightSpec, NodeStyle, ScrollMode, SurfaceBg, TextSize, UiNode, UiSurface,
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
        (COMPOSER_SURFACE, COMPOSER_SLOT),
        (SIDEBAR_SURFACE, SIDEBAR_SLOT),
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
    let Some(session) = shell_state(host).await.and_then(|state| {
        state["selected_session_id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
    }) else {
        return Ok(Value::Null);
    };
    let req = ListDecisionsReq {
        session_id: Some(session.clone()),
        include_resolved: false,
    };
    let listed = resolve::list_records(host, req).await?;
    let cards: Vec<_> = listed.decisions.iter().filter_map(card).collect();
    if cards.is_empty() {
        return Ok(Value::Null);
    }
    let root = bounded_list(format!("decision-stack-{session}"), 360, 8, cards);
    encode(&surface(COMPOSER_SURFACE, root))
}

async fn sidebar_surface<H: Host>(host: &H) -> Result<Value, HostError> {
    let listed = resolve::list_records(host, ListDecisionsReq::default()).await?;
    if listed.decisions.is_empty() {
        return Ok(Value::Null);
    }
    let state = shell_state(host).await.unwrap_or_default();
    let selected = state["selected_session_id"]
        .as_str()
        .filter(|_| state["active_view"] == "chat");
    let root = inbox::list(&listed.decisions, selected);
    encode(&surface(SIDEBAR_SURFACE, root))
}

async fn shell_state<H: Host>(host: &H) -> Option<Value> {
    call_json(host, UI_SHELL, "get_state", &Value::Null)
        .await
        .ok()
}

fn bounded_list(id: String, height: u16, gap: u16, items: Vec<UiNode>) -> UiNode {
    UiNode::Scroll {
        id,
        style: NodeStyle {
            max_height: Some(height),
            padding_y: Some(0),
            ..Default::default()
        },
        mode: ScrollMode::Standard,
        on_near_start: None,
        on_near_end: None,
        children: vec![column(gap, items)],
    }
}

fn card_exit(record: &DecisionRecord) -> Box<ExitMotion> {
    let mut actions = vec!["resolve".to_owned()];
    if let DecisionKind::Questionnaire { steps, .. } = &record.request.kind
        && record.step as usize + 1 == steps.len()
    {
        actions.push("next_step".to_owned());
        actions.push(format!("submit_text:{}", record.id));
    }
    Box::new(ExitMotion {
        kind: ExitKind::SlideDown,
        duration_ms: 140,
        collapse: true,
        on: actions
            .into_iter()
            .map(|action_id| ActionMatch {
                service: services::DECISIONS.to_owned(),
                action_id,
            })
            .collect(),
    })
}

fn card(record: &DecisionRecord) -> Option<UiNode> {
    let mut style = NodeStyle {
        key: Some(format!("decision-card-{}", record.id)),
        exit: Some(card_exit(record)),
        bg: Some(SurfaceBg::Card),
        radius: Some(16),
        border: Some(BorderSide::All),
        animation: Some(enter(AnimationKind::FadeIn, 160)),
        ..Default::default()
    };
    let children = match &record.request.kind {
        DecisionKind::Approval { actions } => card_parts(approval::content(record, actions)),
        DecisionKind::Questionnaire {
            steps,
            submit_label,
        } => question::form(record, steps, submit_label.as_deref(), &mut style)?,
    };
    Some(boxed(style, children))
}

fn card_parts((body, footer): (Vec<UiNode>, UiNode)) -> Vec<UiNode> {
    let body = boxed(
        NodeStyle {
            gap: Some(12),
            padding_x: Some(16),
            padding_y: Some(14),
            ..Default::default()
        },
        body,
    );
    let footer = boxed(
        NodeStyle {
            border: Some(BorderSide::Top),
            padding_x: Some(12),
            padding_y: Some(10),
            ..Default::default()
        },
        vec![footer],
    );
    vec![body, footer]
}

fn header(request: &DecisionRequest, trailing: Option<UiNode>) -> UiNode {
    let mut items = vec![
        icon(request_icon(request), 16, UiTone::Accent),
        grow(vec![label(
            &request.title,
            TextSize::Sm,
            UiTone::Muted,
            FontWeightSpec::Medium,
        )]),
    ];
    items.extend(trailing);
    line(8, items)
}

fn request_icon(request: &DecisionRequest) -> &str {
    request
        .icon
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("message-circle")
}

fn warning(request: &DecisionRequest) -> Option<UiNode> {
    let value = request
        .warning
        .as_deref()
        .filter(|s| !s.trim().is_empty())?;
    Some(boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            gap: Some(8),
            padding_x: Some(12),
            padding_y: Some(10),
            radius: Some(10),
            bg: Some(SurfaceBg::WarningSoft),
            ..Default::default()
        },
        vec![
            icon("triangle-alert", 16, UiTone::Warning),
            grow(vec![text(value, TextSize::Sm, UiTone::Default)]),
        ],
    ))
}

fn thread(request: &DecisionRequest) -> Option<&str> {
    request
        .thread_title
        .as_deref()
        .filter(|s| !s.trim().is_empty())
}

fn enter(kind: AnimationKind, duration_ms: u32) -> AnimationSpec {
    AnimationSpec {
        kind,
        duration_ms,
        easing: AnimationEasing::EaseOut,
        repeat: false,
        live: false,
    }
}

fn boxed(style: NodeStyle, children: Vec<UiNode>) -> UiNode {
    UiNode::Box { style, children }
}

fn column(gap: u16, children: Vec<UiNode>) -> UiNode {
    UiNode::Column { gap, children }
}

fn line(gap: u16, children: Vec<UiNode>) -> UiNode {
    boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            gap: Some(gap),
            ..Default::default()
        },
        children,
    )
}

fn grow(children: Vec<UiNode>) -> UiNode {
    boxed(
        NodeStyle {
            flex_grow: Some(1),
            gap: Some(2),
            ..Default::default()
        },
        children,
    )
}

fn heading(value: &str) -> UiNode {
    UiNode::RichText {
        value: value.to_owned(),
        size: TextSize::Base,
        tone: UiTone::Default,
        bold: true,
        mono: false,
        truncate: false,
        color: None,
        size_px: Some(16),
        weight: Some(FontWeightSpec::Semibold),
    }
}

fn text(value: &str, size: TextSize, tone: UiTone) -> UiNode {
    label(value, size, tone, FontWeightSpec::Normal)
}

fn label(value: &str, size: TextSize, tone: UiTone, weight: FontWeightSpec) -> UiNode {
    UiNode::RichText {
        value: value.to_owned(),
        size,
        tone,
        bold: false,
        mono: false,
        truncate: false,
        color: None,
        size_px: None,
        weight: Some(weight),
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
