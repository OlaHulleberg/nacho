use std::collections::BTreeMap;

use nacho_contracts::projects::{GitStatusRes, ProjectInfo};
use nacho_contracts::runtime::{CloudOnboardingState, RuntimeTarget};
use nacho_contracts::services;
use nacho_contracts::session::{GetEventsReq, GetEventsRes, ListSessionsRes, SessionEvent, SessionMeta};
use nacho_contracts::storage::{KvGetReq, KvGetRes};
use nacho_contracts::tools::{TurnStatusReq, TurnStatusRes};
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, DropdownItem, Justify, NodeStyle, SurfaceBg, TextSize,
    UiNode, UiTone,
};
use nacho_contracts::workspace::{SnapshotReq, SnapshotRes};
use serde_json::{Value, json};

use crate::events;
use crate::host::{Host, HostError, call_json};
use crate::manifest::{ID, SERVICE};
use crate::nodes::{self, Action, Dropdown};
use crate::projects::{self, ProjectsView};
use crate::providers::{self, ProvidersView};
use crate::runtime::{self, RuntimeView};
use crate::state::{self, StudioState};

const CLOUD_SERVICE: &str = "service.runtime.cloudflare";
const CLOUD_PLUGIN: &str = "nacho.runtime.cloudflare";

pub(crate) async fn stage<H: Host>(host: &H) -> Result<UiNode, HostError> {
    let studio = state::load(host).await?;
    let sessions = load_sessions(host).await;
    let runtimes = runtime::view(host, studio.selected_session_id.as_deref()).await;
    let providers = providers::load_synced(host, &studio.selected_provider_id).await;
    let projects = projects::load(host).await;
    let events = load_events(host, &studio).await?;
    let files = load_files(host, &studio).await?;
    let running = turn_running(host, studio.selected_session_id.as_deref()).await;
    let stream_draft = if running {
        load_stream_draft(host, studio.selected_session_id.as_deref()).await
    } else {
        None
    };
    let git = project_status(host, &projects).await;
    let title = thread_title(&studio, &sessions);
    let mut children = vec![header(HeaderData {
        studio: &studio,
        title: &title,
        active: &runtimes.active,
        project: projects.active.as_ref(),
        git: &git,
        has_messages: !events.is_empty(),
    })];
    if let Some(message) = &studio.status_banner {
        children.push(nodes::boxed(
            NodeStyle {
                padding_x: Some(20),
                padding_y: Some(10),
                ..NodeStyle::default()
            },
            vec![banner(message)],
        ));
    }
    if events.is_empty() && stream_draft.is_none() {
        children.push(hero(&runtimes, &providers, &projects));
    } else {
        children.push(stream(&events, &files, running, stream_draft.as_deref()));
        children.push(dock(&runtimes, &providers, &projects, running));
    }
    Ok(nodes::stage(children))
}

async fn load_sessions<H: Host>(host: &H) -> Vec<SessionMeta> {
    call_json::<_, _, ListSessionsRes>(host, services::SESSION, "list_sessions", &Value::Null)
        .await
        .map_or_else(|_| Vec::new(), |response| response.sessions)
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
    match call_json::<_, _, GetEventsRes>(host, services::SESSION, "get_events", &request).await {
        Ok(response) => Ok(response.events),
        Err(_) => Ok(Vec::new()),
    }
}

async fn load_files<H: Host>(
    host: &H,
    studio: &StudioState,
) -> Result<BTreeMap<String, String>, HostError> {
    let Some(session_id) = studio.selected_session_id.clone() else {
        return Ok(BTreeMap::new());
    };
    let request = SnapshotReq { session_id };
    match call_json::<_, _, SnapshotRes>(host, services::WORKSPACE, "snapshot", &request).await {
        Ok(response) => Ok(response.files),
        Err(_) => Ok(BTreeMap::new()),
    }
}

async fn load_stream_draft<H: Host>(host: &H, session_id: Option<&str>) -> Option<String> {
    let session_id = session_id?;
    let request = KvGetReq {
        namespace: "loop_stream".to_owned(),
        key: session_id.to_owned(),
    };
    let response: KvGetRes = call_json(host, services::STORAGE, "kv_get", &request)
        .await
        .ok()?;
    response
        .value
        .and_then(|val| val.as_str().map(str::to_owned))
        .filter(|text| !text.is_empty())
}

async fn turn_running<H: Host>(host: &H, session_id: Option<&str>) -> bool {
    let Some(session_id) = session_id else {
        return false;
    };
    let request = TurnStatusReq {
        session_id: session_id.to_owned(),
    };
    call_json::<_, _, TurnStatusRes>(host, services::LOOP, "turn_status", &request)
        .await
        .is_ok_and(|response| response.running)
}

async fn project_status<H: Host>(host: &H, projects: &ProjectsView) -> GitStatusRes {
    match &projects.active {
        Some(project) => projects::status(host, &project.id).await,
        None => GitStatusRes::default(),
    }
}

fn thread_title(studio: &StudioState, sessions: &[SessionMeta]) -> String {
    let selected = studio.selected_session_id.as_deref();
    sessions
        .iter()
        .find(|session| Some(session.id.as_str()) == selected)
        .map_or_else(|| "New Thread".to_owned(), |session| session.title.clone())
}

pub(crate) fn banner(message: &str) -> UiNode {
    let dismiss = Action::new("conv-banner-dismiss", "service.ui.shell", "dismiss_banner")
        .icon("x")
        .variant(ButtonVariant::Icon)
        .build();
    let left = nodes::row(
        8,
        vec![
            nodes::icon("triangle-alert", 14, UiTone::Warning),
            nodes::text(message, TextSize::Xs, UiTone::Default),
        ],
    );
    let style = NodeStyle {
        axis: Axis::Horizontal,
        align: Some(Align::Center),
        justify: Some(Justify::Between),
        gap: Some(10),
        padding_x: Some(14),
        padding_y: Some(10),
        radius: Some(10),
        bg: Some(SurfaceBg::WarningSoft),
        border: Some(BorderSide::All),
        ..NodeStyle::default()
    };
    nodes::boxed(style, vec![left, dismiss])
}

struct HeaderData<'a> {
    studio: &'a StudioState,
    title: &'a str,
    active: &'a RuntimeTarget,
    project: Option<&'a ProjectInfo>,
    git: &'a GitStatusRes,
    has_messages: bool,
}

fn header(data: HeaderData<'_>) -> UiNode {
    let mut left = Vec::new();
    if !data.studio.sidebar_open {
        left.push(
            Action::new("conv-rail", "service.ui.shell", "toggle_sidebar")
                .icon("panel-left")
                .variant(ButtonVariant::Icon)
                .build(),
        );
    }
    let project_name = data
        .project
        .map_or("Workspace", |project| project.name.as_str());
    left.push(nodes::text(
        format!("{project_name} / {}", data.title),
        TextSize::Sm,
        UiTone::Default,
    ));
    left.push(nodes::row(
        6,
        vec![
            nodes::icon(runtime::icon(data.active), 12, UiTone::Muted),
            nodes::text(data.active.label.as_str(), TextSize::Xs, UiTone::Muted),
        ],
    ));
    if data.has_messages && data.studio.selected_session_id.is_some() {
        left.push(
            Action::new("conv-fork", SERVICE, "fork_session")
                .icon("git-branch")
                .label("Fork")
                .variant(ButtonVariant::Ghost)
                .build(),
        );
    }
    nodes::boxed(
        header_style(),
        vec![nodes::row(10, left), right_actions(data.git)],
    )
}

fn header_style() -> NodeStyle {
    NodeStyle {
        axis: Axis::Horizontal,
        height: Some(44),
        padding_x: Some(16),
        border: Some(BorderSide::Bottom),
        align: Some(Align::Center),
        justify: Some(Justify::Between),
        ..NodeStyle::default()
    }
}

fn right_actions(git: &GitStatusRes) -> UiNode {
    let dirty = git.total_additions + git.total_deletions > 0;
    let mut changes = Action::new("conv-drawer-changes", "service.ui.shell", "toggle_drawer")
        .icon(if dirty { "file-diff" } else { "file-code" })
        .variant(ButtonVariant::Icon)
        .payload(json!({ "drawer": "changes" }));
    if dirty {
        changes = changes.label(&format!("+{} -{}", git.total_additions, git.total_deletions));
    }
    let models = Action::new("conv-jump-settings", "service.ui.shell", "set_view")
        .icon("sliders-horizontal")
        .variant(ButtonVariant::Icon)
        .payload(json!({ "view": "settings" }))
        .build();
    nodes::row(4, vec![changes.build(), models])
}

fn hero(runtimes: &RuntimeView, providers: &ProvidersView, projects: &ProjectsView) -> UiNode {
    let intro = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            align: Some(Align::Center),
            gap: Some(10),
            ..NodeStyle::default()
        },
        vec![
            nodes::avatar(52),
            nodes::bold("What should we build?", TextSize::Xl, UiTone::Default),
            workspace_strip(projects),
        ],
    );
    let mut columns = vec![intro];
    if let Some(card) = setup_card(runtimes, providers) {
        columns.push(card);
    }
    columns.push(composer(ComposerData {
        runtimes,
        providers,
        projects,
        running: false,
    }));
    columns.push(starters());
    let inner = nodes::centered(680, 20, columns);
    let mut style = NodeStyle {
        flex_grow: Some(1),
        align: Some(Align::Center),
        justify: Some(Justify::Center),
        padding_x: Some(28),
        ..NodeStyle::default()
    };
    style.animation = Some(nodes::fade_in());
    nodes::boxed(style, vec![inner])
}

fn workspace_strip(projects: &ProjectsView) -> UiNode {
    let mut items = vec![nodes::icon("folder", 13, UiTone::Muted)];
    match &projects.active {
        Some(project) => {
            items.push(nodes::text(project.name.as_str(), TextSize::Xs, UiTone::Muted));
            if let Some(branch) = &project.git_branch {
                items.push(nodes::text("·", TextSize::Xs, UiTone::Muted));
                items.push(nodes::icon("git-branch", 13, UiTone::Muted));
                items.push(nodes::text(branch.as_str(), TextSize::Xs, UiTone::Muted));
            }
        }
        None => items.push(nodes::text("No workspace", TextSize::Xs, UiTone::Muted)),
    }
    nodes::row(6, items)
}

fn setup_card(runtimes: &RuntimeView, providers: &ProvidersView) -> Option<UiNode> {
    if !providers.state.ready {
        return Some(provider_card());
    }
    if runtime::onboarding_visible(&runtimes.list.onboarding) {
        return Some(cloud_card(&runtimes.list.onboarding));
    }
    None
}

fn provider_card() -> UiNode {
    let title = nodes::row(
        8,
        vec![
            nodes::icon("key-round", 16, UiTone::Accent),
            nodes::bold("Connect a Model Provider", TextSize::Sm, UiTone::Default),
        ],
    );
    let description = nodes::text(
        "Add an API key or select Ollama to start running real coding threads.",
        TextSize::Xs,
        UiTone::Muted,
    );
    let configure = Action::new("setup-models", "service.ui.shell", "set_view")
        .icon("sliders-horizontal")
        .label("Configure Models")
        .variant(ButtonVariant::Secondary)
        .payload(json!({ "view": "settings" }))
        .build();
    setup_card_style(vec![title, description, nodes::row(8, vec![configure])])
}

fn setup_card_style(children: Vec<UiNode>) -> UiNode {
    let mut style = NodeStyle {
        axis: Axis::Vertical,
        gap: Some(10),
        max_width: Some(720),
        padding_x: Some(16),
        padding_y: Some(14),
        radius: Some(12),
        bg: Some(SurfaceBg::Card),
        border: Some(BorderSide::All),
        ..NodeStyle::default()
    };
    style.animation = Some(nodes::slide_up());
    nodes::boxed(style, children)
}

fn cloud_card(onboarding: &CloudOnboardingState) -> UiNode {
    let title = nodes::row(
        8,
        vec![
            nodes::icon("cloud", 16, UiTone::Accent),
            nodes::bold(runtime::onboarding_title(onboarding), TextSize::Sm, UiTone::Default),
        ],
    );
    let mut children = vec![title, onboarding_subtitle(onboarding)];
    if runtime::onboarding_busy(onboarding) {
        children.push(UiNode::Spinner {
            label: Some("Connecting...".to_owned()),
            size: None,
        });
    }
    children.push(onboarding_actions(onboarding));
    setup_card_style(children)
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
            nodes::text(message.as_str(), TextSize::Xs, UiTone::Warning)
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
    let label = if retry { "Try again" } else { "Sign in with Cloudflare" };
    let primary = Action::new("cf-sign-in", CLOUD_SERVICE, "sign_in")
        .plugin_id(CLOUD_PLUGIN)
        .icon("cloud")
        .label(label)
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

struct ComposerData<'a> {
    runtimes: &'a RuntimeView,
    providers: &'a ProvidersView,
    projects: &'a ProjectsView,
    running: bool,
}

fn composer(data: ComposerData<'_>) -> UiNode {
    UiNode::Composer {
        field_id: "prompt".to_owned(),
        placeholder: "Describe what you want to build, / commands, @ files".to_owned(),
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "send_prompt".to_owned(),
        bottom_left: left_controls(data.runtimes, data.projects),
        bottom_right: right_controls(data.providers, data.running),
    }
}

fn left_controls(runtimes: &RuntimeView, projects: &ProjectsView) -> Vec<UiNode> {
    let runtime = Dropdown::new("composer-runtime-dd", runtimes.active.label.as_str())
        .icon(runtime::icon(&runtimes.active))
        .items(runtime_items(runtimes))
        .build();
    let mut controls = vec![runtime];
    if !projects.projects.is_empty() {
        let label = projects.active.as_ref().map_or("Workspace", |project| project.name.as_str());
        controls.push(
            Dropdown::new("composer-project-dd", label)
                .icon("folder")
                .items(project_items(projects))
                .build(),
        );
    }
    controls
}

fn right_controls(providers: &ProvidersView, running: bool) -> Vec<UiNode> {
    let label = providers::model_label(&providers.state);
    let model = Dropdown::new("composer-model-dd", label.as_str())
        .icon("sparkles")
        .items(model_items(providers))
        .build();
    let send = if running {
        Action::new("conv-stop", SERVICE, "stop_turn")
            .icon("square")
            .variant(ButtonVariant::Danger)
            .build()
    } else {
        Action::new("conv-send", SERVICE, "send_prompt")
            .icon("arrow-up")
            .variant(ButtonVariant::CircleSend)
            .fields(&["prompt"])
            .build()
    };
    vec![model, send]
}

fn runtime_items(runtimes: &RuntimeView) -> Vec<DropdownItem> {
    runtimes
        .list
        .runtimes
        .iter()
        .map(|target| DropdownItem {
            id: format!("composer-runtime-{}", target.id),
            label: target.label.clone(),
            subtitle: Some(target.description.clone()),
            icon: Some(runtime::icon(target).to_owned()),
            badge: None,
            active: target.id == runtimes.active.id,
            disabled: false,
            service: SERVICE.to_owned(),
            plugin_id: ID.to_owned(),
            action_id: "set_runtime".to_owned(),
            payload: json!({ "runtime_id": &target.id }),
        })
        .collect()
}

fn project_items(projects: &ProjectsView) -> Vec<DropdownItem> {
    let mut items: Vec<DropdownItem> = projects
        .projects
        .iter()
        .map(|project| DropdownItem {
            id: format!("composer-project-{}", project.id),
            label: project.name.clone(),
            subtitle: Some(project.root_path.clone()),
            icon: Some("folder".to_owned()),
            badge: project.git_branch.clone(),
            active: Some(&project.id) == projects.active.as_ref().map(|item| &item.id),
            disabled: false,
            service: SERVICE.to_owned(),
            plugin_id: ID.to_owned(),
            action_id: "set_project".to_owned(),
            payload: json!({ "project_id": &project.id }),
        })
        .collect();
    items.push(DropdownItem {
        id: "composer-project-manage".to_owned(),
        label: "Manage workspaces...".to_owned(),
        subtitle: None,
        icon: Some("sliders-horizontal".to_owned()),
        badge: None,
        active: false,
        disabled: false,
        service: "service.ui.shell".to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "set_view".to_owned(),
        payload: json!({ "view": "settings" }),
    });
    items
}

fn model_items(providers: &ProvidersView) -> Vec<DropdownItem> {
    let multi_provider = providers
        .state
        .providers
        .iter()
        .filter(|provider| providers::ready(provider))
        .count()
        > 1;
    let mut items: Vec<DropdownItem> = providers::choices(&providers.state)
        .into_iter()
        .map(|choice| {
            let (short, vendor) = providers::split_model_display(&choice.model);
            let badge = vendor
                .map(str::to_owned)
                .or_else(|| multi_provider.then_some(choice.provider_label.clone()));
            DropdownItem {
                id: format!("composer-model-{}-{}", choice.provider_id, choice.model),
                label: short.to_owned(),
                subtitle: None,
                icon: None,
                badge,
                active: choice.provider_id == providers.state.active_provider_id
                    && choice.model == providers.state.active_model,
                disabled: false,
                service: SERVICE.to_owned(),
                plugin_id: ID.to_owned(),
                action_id: "set_model".to_owned(),
                payload: json!({ "provider_id": &choice.provider_id, "model": &choice.model }),
            }
        })
        .collect();
    items.push(DropdownItem {
        id: "composer-model-configure".to_owned(),
        label: "Configure models...".to_owned(),
        subtitle: None,
        icon: Some("sliders-horizontal".to_owned()),
        badge: None,
        active: false,
        disabled: false,
        service: "service.ui.shell".to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "set_view".to_owned(),
        payload: json!({ "view": "settings" }),
    });
    items
}

fn starters() -> UiNode {
    let entries = [
        (
            "starter-git",
            "git-branch",
            "Inspect changes",
            "Check git status & recent diffs",
            "Inspect this workspace structure, git branch, and recent changes, then summarize what this project does.",
        ),
        (
            "starter-arch",
            "layers",
            "Map architecture",
            "Survey key modules & entrypoints",
            "Explore the key source files in this workspace and give me a concise architectural overview.",
        ),
        (
            "starter-tests",
            "terminal",
            "Run test suite",
            "Execute checks & report failures",
            "Run the project's test or check suite using run_command and report the results.",
        ),
    ];
    let cards = entries
        .iter()
        .map(|(id, icon, title, subtitle, prompt)| {
            nodes::boxed(
                NodeStyle {
                    axis: Axis::Vertical,
                    radius: Some(12),
                    padding_x: Some(4),
                    padding_y: Some(4),
                    bg: Some(SurfaceBg::Card),
                    border: Some(BorderSide::All),
                    ..NodeStyle::default()
                },
                vec![UiNode::ListItem {
                    id: (*id).to_owned(),
                    icon: Some((*icon).to_owned()),
                    title: (*title).to_owned(),
                    subtitle: Some((*subtitle).to_owned()),
                    trailing: None,
                    badge: None,
                    active: false,
                    service: SERVICE.to_owned(),
                    plugin_id: ID.to_owned(),
                    action_id: "send_quick_prompt".to_owned(),
                    payload: json!({ "prompt": prompt }),
                }],
            )
        })
        .collect();
    UiNode::Grid {
        columns: 3,
        gap: 10,
        children: cards,
    }
}

fn stream(
    events: &[SessionEvent],
    files: &BTreeMap<String, String>,
    running: bool,
    draft: Option<&str>,
) -> UiNode {
    let mut children = events::build(events, files);
    if let Some(text) = draft {
        children.push(live_draft(text));
    }
    if running {
        children.push(running_row(draft.is_some()));
    }
    let inner = nodes::centered(760, 16, children);
    UiNode::Scroll {
        id: "chat-scroll".to_owned(),
        style: NodeStyle {
            axis: Axis::Vertical,
            flex_grow: Some(1),
            padding_x: Some(24),
            padding_y: Some(20),
            animation: Some(nodes::fade_in()),
            ..NodeStyle::default()
        },
        children: vec![inner],
    }
}

fn live_draft(text: &str) -> UiNode {
    let markdown = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![UiNode::Markdown {
            id: "assistant-live-stream".to_owned(),
            content: text.to_owned(),
        }],
    );
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            gap: Some(12),
            align: Some(Align::Start),
            ..NodeStyle::default()
        },
        vec![nodes::avatar(22), markdown],
    )
}

fn running_row(streaming: bool) -> UiNode {
    let spinner = UiNode::Spinner {
        label: Some(if streaming { "Streaming..." } else { "Thinking..." }.to_owned()),
        size: None,
    };
    let stop = Action::new("conv-stream-stop", SERVICE, "stop_turn")
        .icon("square")
        .label("Stop")
        .variant(ButtonVariant::Danger)
        .build();
    nodes::row(10, vec![spinner, stop])
}

fn dock(
    runtimes: &RuntimeView,
    providers: &ProvidersView,
    projects: &ProjectsView,
    running: bool,
) -> UiNode {
    let data = ComposerData {
        runtimes,
        providers,
        projects,
        running,
    };
    let inner = nodes::centered(760, 0, vec![composer(data)]);
    nodes::boxed(
        NodeStyle {
            padding_x: Some(24),
            padding_y: Some(14),
            ..NodeStyle::default()
        },
        vec![inner],
    )
}