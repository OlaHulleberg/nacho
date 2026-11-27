use std::collections::BTreeMap;

use nacho_contracts::runtime::{CloudOnboardingState, RuntimeTarget};
use nacho_contracts::services;
use nacho_contracts::session::{
    GetEventsReq, GetEventsRes, ListSessionsRes, SessionEvent, SessionMeta,
};
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, Justify, NodeStyle, SurfaceBg, TextSize, UiNode,
    UiSlot, UiSurface, UiTone,
};
use nacho_contracts::workspace::{SnapshotReq, SnapshotRes};
use serde_json::{Value, json};

use crate::api::PRIORITY;
use crate::events;
use crate::host::{Host, HostError, call_json, encode};
use crate::manifest::{ID, SERVICE};
use crate::nodes::{self, Action};
use crate::runtime::{self, RuntimeView};
use crate::state::{self, StudioState};

pub(crate) const SURFACE_ID: &str = "nacho.ui.conversation.center-stage";
const CLOUD_SERVICE: &str = "service.runtime.cloudflare";
const CLOUD_PLUGIN: &str = "nacho.runtime.cloudflare";

pub(crate) async fn render<H: Host>(host: &H) -> Result<Value, HostError> {
    let studio = state::load(host).await?;
    let sessions: ListSessionsRes =
        call_json(host, services::SESSION, "list_sessions", &Value::Null).await?;
    let title = thread_title(&studio, &sessions.sessions);
    let events = load_events(host, &studio).await?;
    let files = load_files(host, &studio).await?;
    let runtimes = runtime::view(host, studio.selected_session_id.as_deref()).await;
    let mut children = vec![header(&studio, &title, &runtimes.active)];
    if events.is_empty() {
        children.push(hero(&runtimes));
    } else {
        children.push(stream(&events, &files));
        children.push(dock(&runtimes.active));
    }
    encode(&UiSurface {
        id: SURFACE_ID.to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        slot: UiSlot::Named {
            name: "center_stage".to_owned(),
        },
        priority: PRIORITY,
        root: nodes::stage(children),
    })
}

async fn load_events<H: Host>(
    host: &H,
    studio: &StudioState,
) -> Result<Vec<SessionEvent>, HostError> {
    let Some(session_id) = studio.selected_session_id.clone() else {
        return Ok(Vec::new());
    };
    let request = GetEventsReq {
        session_id,
        after_seq: 0,
        limit: None,
    };
    let response: GetEventsRes = call_json(host, services::SESSION, "get_events", &request).await?;
    Ok(response.events)
}

async fn load_files<H: Host>(
    host: &H,
    studio: &StudioState,
) -> Result<BTreeMap<String, String>, HostError> {
    let Some(session_id) = studio.selected_session_id.clone() else {
        return Ok(BTreeMap::new());
    };
    let request = SnapshotReq { session_id };
    let response: SnapshotRes = call_json(host, services::WORKSPACE, "snapshot", &request).await?;
    Ok(response.files)
}

fn thread_title(studio: &StudioState, sessions: &[SessionMeta]) -> String {
    let selected = studio.selected_session_id.as_deref();
    sessions
        .iter()
        .find(|session| Some(session.id.as_str()) == selected)
        .map_or_else(|| "New Session".to_owned(), |session| session.title.clone())
}

fn header(studio: &StudioState, title: &str, active: &RuntimeTarget) -> UiNode {
    let mut left: Vec<UiNode> = Vec::new();
    if !studio.sidebar_open {
        left.push(
            Action::new("conv-rail", "service.ui.shell", "toggle_sidebar")
                .icon("panel-left")
                .variant(ButtonVariant::Icon)
                .build(),
        );
    }
    left.push(nodes::bold(title, TextSize::Sm, UiTone::Default));
    if studio.selected_session_id.is_some() {
        left.push(runtime_indicator(active));
        left.push(
            Action::new("conv-fork", SERVICE, "fork_session")
                .icon("git-branch")
                .label("Fork")
                .variant(ButtonVariant::Ghost)
                .build(),
        );
    }
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            height: Some(48),
            padding_x: Some(16),
            border: Some(BorderSide::Bottom),
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            ..NodeStyle::default()
        },
        vec![nodes::row(8, left), drawer_toggles()],
    )
}

fn runtime_indicator(active: &RuntimeTarget) -> UiNode {
    nodes::row(
        6,
        vec![
            nodes::icon(runtime::icon(active), 12, UiTone::Muted),
            nodes::text(&active.label, TextSize::Xs, UiTone::Muted),
        ],
    )
}

fn drawer_toggles() -> UiNode {
    let entries = [
        ("conv-drawer-plugins", "puzzle", "plugins"),
        ("conv-drawer-files", "file-code", "files"),
        ("conv-drawer-marketplace", "store", "marketplace"),
    ];
    let buttons = entries
        .iter()
        .map(|(id, icon, drawer)| {
            Action::new(id, "service.ui.shell", "toggle_drawer")
                .icon(icon)
                .variant(ButtonVariant::Icon)
                .payload(json!({ "drawer": drawer }))
                .build()
        })
        .collect();
    nodes::row(2, buttons)
}

fn hero(runtimes: &RuntimeView) -> UiNode {
    let brand = nodes::row(
        12,
        vec![
            nodes::avatar(42),
            nodes::bold("Nacho", TextSize::Xl, UiTone::Default),
            nodes::badge("Preview", UiTone::Muted),
        ],
    );
    let strip = nodes::row(
        6,
        vec![
            nodes::icon("folder", 13, UiTone::Muted),
            nodes::text("workspace", TextSize::Xs, UiTone::Muted),
            nodes::text("·", TextSize::Xs, UiTone::Muted),
            nodes::icon("sparkles", 13, UiTone::Muted),
            nodes::text("Code Mode", TextSize::Xs, UiTone::Muted),
        ],
    );
    let mut columns = vec![brand, strip];
    if let Some(card) = onboarding_card(&runtimes.list.onboarding) {
        columns.push(card);
    }
    columns.push(composer(false, &runtimes.active));
    columns.push(starters());
    let inner = nodes::centered(700, 18, columns);
    nodes::boxed(
        NodeStyle {
            flex_grow: Some(1),
            align: Some(Align::Center),
            justify: Some(Justify::Center),
            padding_x: Some(24),
            ..NodeStyle::default()
        },
        vec![inner],
    )
}

fn onboarding_card(onboarding: &CloudOnboardingState) -> Option<UiNode> {
    if !runtime::onboarding_visible(onboarding) {
        return None;
    }
    let title = nodes::row(
        8,
        vec![
            nodes::icon("cloud", 16, UiTone::Accent),
            nodes::bold(
                runtime::onboarding_title(onboarding),
                TextSize::Sm,
                UiTone::Default,
            ),
        ],
    );
    let card = nodes::boxed(
        NodeStyle {
            bg: Some(SurfaceBg::Card),
            border: Some(BorderSide::All),
            radius: Some(12),
            padding_x: Some(16),
            padding_y: Some(14),
            gap: Some(10),
            max_width: Some(700),
            ..NodeStyle::default()
        },
        vec![
            title,
            onboarding_subtitle(onboarding),
            onboarding_actions(onboarding),
        ],
    );
    Some(card)
}

fn onboarding_subtitle(onboarding: &CloudOnboardingState) -> UiNode {
    match onboarding {
        CloudOnboardingState::SigningIn => nodes::text(
            "Complete sign-in in your browser to connect your account.",
            TextSize::Xs,
            UiTone::Muted,
        ),
        CloudOnboardingState::SettingUp => nodes::text(
            "Deploying your personal Nacho worker automatically.",
            TextSize::Xs,
            UiTone::Muted,
        ),
        CloudOnboardingState::Error { message } => {
            nodes::text(message.clone(), TextSize::Xs, UiTone::Warning)
        }
        _ => nodes::text(
            "Cloud threads stay durable across devices with zero URL setup.",
            TextSize::Xs,
            UiTone::Muted,
        ),
    }
}

fn onboarding_actions(onboarding: &CloudOnboardingState) -> UiNode {
    let retry = matches!(onboarding, CloudOnboardingState::Error { .. });
    let sign_in_label = if retry {
        "Try again"
    } else {
        "Sign in with Cloudflare"
    };
    let primary = Action::new("cf-sign-in", CLOUD_SERVICE, "sign_in")
        .plugin_id(CLOUD_PLUGIN)
        .icon("cloud")
        .label(sign_in_label)
        .variant(ButtonVariant::Primary)
        .disabled(runtime::onboarding_busy(onboarding))
        .build();
    let skip = Action::new("cf-skip", CLOUD_SERVICE, "skip")
        .plugin_id(CLOUD_PLUGIN)
        .label("Skip — use this machine")
        .variant(ButtonVariant::Ghost)
        .build();
    nodes::row(8, vec![primary, skip])
}

fn composer(resume: bool, active: &RuntimeTarget) -> UiNode {
    let mut right: Vec<UiNode> = Vec::new();
    if resume {
        right.push(
            Action::new("conv-resume", SERVICE, "resume")
                .label("Resume")
                .variant(ButtonVariant::Ghost)
                .build(),
        );
    }
    right.push(nodes::mono("mock-v1", TextSize::Xs, UiTone::Muted));
    right.push(
        Action::new("conv-send", SERVICE, "send_prompt")
            .icon("arrow-up")
            .variant(ButtonVariant::CircleSend)
            .fields(&["prompt"])
            .build(),
    );
    let left = vec![
        Action::new("conv-attach", SERVICE, "attach")
            .icon("plus")
            .variant(ButtonVariant::Icon)
            .build(),
        runtime_pill(active),
    ];
    UiNode::Composer {
        field_id: "prompt".to_owned(),
        placeholder: "Describe what you want to build, / commands, @ files".to_owned(),
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "send_prompt".to_owned(),
        bottom_left: left,
        bottom_right: right,
    }
}

fn runtime_pill(active: &RuntimeTarget) -> UiNode {
    Action::new("conv-runtime-pill", SERVICE, "cycle_runtime")
        .icon(runtime::icon(active))
        .label(&active.label)
        .variant(ButtonVariant::Ghost)
        .build()
}

fn starters() -> UiNode {
    let entries = [
        (
            "starter-hello",
            "sparkles",
            "Create hello.txt",
            "Create hello.txt with a friendly greeting.",
        ),
        (
            "starter-note",
            "file-code",
            "Write note.md & ls",
            "Write note.md and list the workspace files.",
        ),
        (
            "starter-wasm",
            "terminal",
            "Run WASM echo",
            "Run a WASM echo script that prints hello.",
        ),
    ];
    let chips = entries
        .iter()
        .map(|(id, icon, label, prompt)| {
            Action::new(id, SERVICE, "send_quick_prompt")
                .icon(icon)
                .label(label)
                .variant(ButtonVariant::Ghost)
                .payload(json!({ "prompt": prompt }))
                .build()
        })
        .collect();
    nodes::justify_row(8, Justify::Center, chips)
}

fn stream(events: &[SessionEvent], files: &BTreeMap<String, String>) -> UiNode {
    let inner = nodes::centered(760, 16, events::build(events, files));
    UiNode::Scroll {
        id: "chat-scroll".to_owned(),
        style: NodeStyle {
            axis: Axis::Vertical,
            flex_grow: Some(1),
            padding_x: Some(24),
            padding_y: Some(20),
            ..NodeStyle::default()
        },
        children: vec![inner],
    }
}

fn dock(active: &RuntimeTarget) -> UiNode {
    let inner = nodes::centered(760, 0, vec![composer(true, active)]);
    nodes::boxed(
        NodeStyle {
            padding_x: Some(24),
            padding_y: Some(14),
            ..NodeStyle::default()
        },
        vec![inner],
    )
}
