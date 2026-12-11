use nacho_contracts::llm::{PermissionMode, ReasoningEffort};
use nacho_contracts::runtime::RuntimeReadiness;
use nacho_contracts::ui::{
    Align, Axis, ButtonVariant, DropdownItem, DropdownPin, DropdownSegmentOption,
    DropdownSegmentPicker, DropdownSidePanel, Justify, MenuDivider, MenuPlacement, NodeStyle,
    SuggestGroup, TextSize, UiNode, UiTone,
};
use serde_json::json;

use crate::manifest::{ID, SERVICE};
use crate::nodes::{self, Action, Dropdown};
use crate::projects::ProjectsView;
use crate::providers::{self, ProvidersView};
use crate::runtime::{self, RuntimeView};

pub(super) fn hero(composer: ComposerData<'_>) -> UiNode {
    let ComposerData {
        runtimes,
        providers,
        projects,
        ..
    } = composer;
    let headline = match &projects.active {
        Some(project) => format!("What should we build in {}?", project.name),
        None => "What should we build?".to_owned(),
    };
    let subtitle = hero_subtitle(runtimes, providers, projects);
    let heading = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            align: Some(Align::Center),
            gap: Some(8),
            padding_y: Some(6),
            ..NodeStyle::default()
        },
        vec![
            nodes::avatar(34),
            nodes::bold(headline, TextSize::Xl, UiTone::Default),
            nodes::text(subtitle, TextSize::Sm, UiTone::Muted),
        ],
    );
    let surface = composer_surface(ComposerData {
        running: false,
        ..composer
    });
    let columns = vec![heading, surface, starters()];
    let inner = nodes::centered(720, 18, columns);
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

fn hero_subtitle(
    runtimes: &RuntimeView,
    providers: &ProvidersView,
    projects: &ProjectsView,
) -> String {
    if !providers.state.ready {
        return "Connect a model provider in Settings to start coding.".to_owned();
    }
    match projects
        .active
        .as_ref()
        .and_then(|p| p.git_branch.as_deref())
    {
        Some(branch) => format!("Running on {} · branch {branch}", runtimes.active.label),
        None => format!("Running on {}", runtimes.active.label),
    }
}

#[derive(Clone, Copy)]
pub(super) struct ComposerData<'a> {
    pub(super) runtimes: &'a RuntimeView,
    pub(super) providers: &'a ProvidersView,
    pub(super) projects: &'a ProjectsView,
    pub(super) suggest: &'a [SuggestGroup],
    pub(super) running: bool,
    pub(super) attachment_scope: Option<&'a str>,
}

pub(super) fn composer_surface(data: ComposerData<'_>) -> UiNode {
    let supports_attachments = data.providers.state.active_supports_vision;
    let attachment_scope = data.attachment_scope.map(str::to_owned);
    let attachment_hint = if attachment_scope.is_some() {
        Some("Attach files (or paste / drop)".to_owned())
    } else if !data.providers.state.ready {
        Some("Connect a vision-capable model to attach images".to_owned())
    } else if supports_attachments {
        Some("Attach images (or paste / drop)".to_owned())
    } else {
        let model = providers::split_model_display(&data.providers.state.active_model).0;
        Some(format!("{model} does not support image attachments"))
    };
    let placeholder = if data.running {
        "Send a follow-up to steer the current turn..."
    } else {
        "Ask anything, @ to mention files, / for commands"
    };
    let card = UiNode::Composer {
        field_id: "prompt".to_owned(),
        placeholder: placeholder.to_owned(),
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "send_prompt".to_owned(),
        supports_attachments,
        attachment_scope,
        attachment_hint,
        bottom_left: composer_left(data.providers),
        bottom_right: composer_right(data.running),
        suggest: data.suggest.to_vec(),
    };
    let strip = context_strip(data.runtimes, data.providers, data.projects);
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(6),
            ..NodeStyle::default()
        },
        vec![card, strip],
    )
}

fn composer_left(providers: &ProvidersView) -> Vec<UiNode> {
    let label = providers::model_label(&providers.state);
    let icon = providers::active_provider_icon(&providers.state);
    let model = Dropdown::new("composer-model-dd", label.as_str())
        .icon(icon.as_deref().unwrap_or("sparkles"))
        .placement(MenuPlacement::Top)
        .items(model_items(providers))
        .side_panel(reasoning_side_panel(providers))
        .build();
    let mut controls = vec![model];
    if providers.state.ready {
        let mode = providers.state.active_permission_mode;
        let (perm_label, _, perm_icon) = permission_mode_meta(mode);
        let perm = Dropdown::new("composer-permission-dd", perm_label)
            .icon(perm_icon)
            .placement(MenuPlacement::Top)
            .items(permission_dropdown_items(providers))
            .build();
        controls.push(perm);
    }
    controls
}

fn composer_right(running: bool) -> Vec<UiNode> {
    let send = Action::new("conv-send", SERVICE, "send_prompt")
        .icon("arrow-up")
        .tooltip(if running {
            "Queue follow-up (Enter)"
        } else {
            "Send message (Enter)"
        })
        .variant(ButtonVariant::CircleSend)
        .fields(&["prompt"])
        .build();
    if !running {
        return vec![send];
    }
    let stop = Action::new("conv-stop", SERVICE, "stop_turn")
        .icon("square")
        .tooltip("Stop generating")
        .variant(ButtonVariant::CircleStop)
        .build();
    vec![stop, send]
}

pub(super) fn context_strip(
    runtimes: &RuntimeView,
    providers: &ProvidersView,
    projects: &ProjectsView,
) -> UiNode {
    let mut left = vec![
        Dropdown::new("composer-runtime-dd", runtimes.active.label.as_str())
            .icon(runtime::icon(&runtimes.active))
            .placement(MenuPlacement::Top)
            .items(runtime_items(runtimes))
            .build(),
    ];
    let (ws_label, ws_icon) = match projects.active.as_ref() {
        Some(project) => (project.name.as_str(), "folder"),
        None => ("No workspace", "globe"),
    };
    left.push(
        Dropdown::new("composer-project-dd", ws_label)
            .icon(ws_icon)
            .placement(MenuPlacement::Top)
            .items(project_items(projects))
            .build(),
    );
    if let Some(branch) = projects
        .active
        .as_ref()
        .and_then(|project| project.git_branch.as_deref())
    {
        left.push(nodes::row(
            5,
            vec![
                nodes::icon("git-branch", 12, UiTone::Muted),
                nodes::text(branch, TextSize::Xs, UiTone::Muted),
            ],
        ));
    }
    let right = context_strip_right(runtimes, providers);
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            padding_x: Some(4),
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            gap: Some(8),
            ..NodeStyle::default()
        },
        vec![nodes::row(4, left), right],
    )
}

fn context_strip_right(runtimes: &RuntimeView, providers: &ProvidersView) -> UiNode {
    if !providers.state.ready {
        return Action::new("setup-models", "service.ui.shell", "set_view")
            .icon("key-round")
            .label("Connect model")
            .variant(ButtonVariant::Secondary)
            .payload(json!({ "view": "settings" }))
            .build();
    }
    if runtimes.active.readiness != RuntimeReadiness::Ready
        && let Some(action) = runtimes.active.connect_action.as_deref()
    {
        let label = format!("Connect {}", runtimes.active.label);
        return Action::new(
            &format!("runtime-connect-{}", runtimes.active.id),
            &runtimes.active.service,
            action,
        )
        .plugin_id(&runtimes.active.plugin_id)
        .icon(runtime::icon(&runtimes.active))
        .label(&label)
        .variant(ButtonVariant::Ghost)
        .disabled(runtimes.active.readiness == RuntimeReadiness::SettingUp)
        .build();
    }
    nodes::text("Enter to send", TextSize::Xs, UiTone::Muted)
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
            group: None,
            group_icon: None,
            subgroup: None,
            subgroup_icon: None,
            divider: MenuDivider::None,
            active: target.id == runtimes.active.id,
            disabled: false,
            tone: UiTone::Default,
            service: SERVICE.to_owned(),
            plugin_id: ID.to_owned(),
            action_id: "set_runtime".to_owned(),
            payload: json!({ "runtime_id": &target.id }),
            pin: None,
        })
        .collect()
}

fn compact_workspace_path(root_path: &str) -> String {
    let trimmed = root_path.trim().trim_end_matches('/');
    if let Some(rest) = trimmed.strip_prefix("/home/")
        && let Some((_, tail)) = rest.split_once('/')
    {
        return format!("~/{tail}");
    }
    if let Some(rest) = trimmed.strip_prefix("/Users/")
        && let Some((_, tail)) = rest.split_once('/')
    {
        return format!("~/{tail}");
    }
    trimmed.to_owned()
}

fn project_items(projects: &ProjectsView) -> Vec<DropdownItem> {
    let mut items = vec![no_workspace_item(projects.active.is_none())];
    for (idx, project) in projects.projects.iter().enumerate() {
        items.push(DropdownItem {
            id: format!("composer-project-{}", project.id),
            label: project.name.clone(),
            subtitle: Some(compact_workspace_path(&project.root_path)),
            icon: Some("folder".to_owned()),
            badge: project.git_branch.clone(),
            group: None,
            group_icon: None,
            subgroup: None,
            subgroup_icon: None,
            divider: if idx == 0 {
                MenuDivider::Before
            } else {
                MenuDivider::None
            },
            active: Some(&project.id) == projects.active.as_ref().map(|item| &item.id),
            disabled: false,
            tone: UiTone::Default,
            service: SERVICE.to_owned(),
            plugin_id: ID.to_owned(),
            action_id: "set_project".to_owned(),
            payload: json!({ "project_id": &project.id }),
            pin: None,
        });
    }
    items.push(manage_workspaces_item());
    items
}

fn no_workspace_item(active: bool) -> DropdownItem {
    DropdownItem {
        id: "composer-project-none".to_owned(),
        label: "No workspace".to_owned(),
        subtitle: Some("Chat without a folder".to_owned()),
        icon: Some("globe".to_owned()),
        badge: None,
        group: None,
        group_icon: None,
        subgroup: None,
        subgroup_icon: None,
        divider: MenuDivider::None,
        active,
        disabled: false,
        tone: UiTone::Default,
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "set_project".to_owned(),
        payload: json!({ "project_id": "" }),
        pin: None,
    }
}

fn manage_workspaces_item() -> DropdownItem {
    DropdownItem {
        id: "composer-project-manage".to_owned(),
        label: "Manage workspaces...".to_owned(),
        subtitle: None,
        icon: Some("sliders-horizontal".to_owned()),
        badge: None,
        group: None,
        group_icon: None,
        subgroup: None,
        subgroup_icon: None,
        divider: MenuDivider::Before,
        active: false,
        disabled: false,
        tone: UiTone::Default,
        service: "service.ui.shell".to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "set_view".to_owned(),
        payload: json!({ "view": "settings" }),
        pin: None,
    }
}

pub(crate) fn model_choice_items(providers: &ProvidersView, prefix: &str) -> Vec<DropdownItem> {
    providers::choices(&providers.state)
        .into_iter()
        .map(|choice| {
            let (_, vendor) = providers::split_model_display(&choice.model);
            let icon = choice
                .provider_icon
                .clone()
                .or_else(|| Some("sparkles".to_owned()));
            let pinned = providers::is_pinned(&providers.pinned, &choice.provider_id, &choice.model);
            let payload = json!({
                "provider_id": &choice.provider_id,
                "model": &choice.model
            });
            let (group, group_icon, subgroup, subgroup_icon) =
                model_item_grouping(&choice, providers.engine.as_ref(), &icon);
            DropdownItem {
                id: format!("{prefix}-{}-{}", choice.provider_id, choice.model),
                label: choice.model_label,
                subtitle: None,
                icon,
                badge: vendor.map(str::to_owned),
                group,
                group_icon,
                subgroup,
                subgroup_icon,
                divider: MenuDivider::None,
                active: choice.provider_id == providers.state.active_provider_id
                    && choice.model == providers.state.active_model,
                disabled: false,
                tone: UiTone::Default,
                service: SERVICE.to_owned(),
                plugin_id: ID.to_owned(),
                action_id: "set_model".to_owned(),
                payload: payload.clone(),
                pin: Some(DropdownPin {
                    pinned,
                    action_id: "toggle_pin_model".to_owned(),
                    payload,
                }),
            }
        })
        .collect()
}

type ItemGrouping = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

fn model_item_grouping(
    choice: &providers::ModelChoice,
    engine: Option<&nacho_contracts::agent::AgentEngineDescriptor>,
    icon: &Option<String>,
) -> ItemGrouping {
    if choice.provider_service != nacho_contracts::services::ACP_REMOTE
        && let Some(eng) = engine
    {
        return (
            Some(eng.label.clone()),
            Some(eng.icon.clone()),
            Some(choice.provider_label.clone()),
            icon.clone(),
        );
    }
    (Some(choice.provider_label.clone()), icon.clone(), None, None)
}

fn model_items(providers: &ProvidersView) -> Vec<DropdownItem> {
    let mut items = model_choice_items(providers, "composer-model");
    if providers.state.ready && !providers.state.active_provider_id.is_empty() {
        items.push(DropdownItem {
            id: "composer-model-refresh".to_owned(),
            label: "Refresh models".to_owned(),
            subtitle: None,
            icon: Some("refresh-cw".to_owned()),
            badge: None,
            group: None,
            group_icon: None,
            subgroup: None,
            subgroup_icon: None,
            divider: MenuDivider::Before,
            active: false,
            disabled: false,
            tone: UiTone::Default,
            service: SERVICE.to_owned(),
            plugin_id: ID.to_owned(),
            action_id: "refresh_models".to_owned(),
            payload: json!({ "provider_id": providers.state.active_provider_id }),
            pin: None,
        });
    }
    items.push(DropdownItem {
        id: "composer-model-configure".to_owned(),
        label: "Configure agents...".to_owned(),
        subtitle: None,
        icon: Some("sliders-horizontal".to_owned()),
        badge: None,
        group: None,
        group_icon: None,
        subgroup: None,
        subgroup_icon: None,
        divider: MenuDivider::Before,
        active: false,
        disabled: false,
        tone: UiTone::Default,
        service: "service.ui.shell".to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "set_view".to_owned(),
        payload: json!({ "view": "settings" }),
        pin: None,
    });
    items
}

pub(crate) fn reasoning_side_panel(providers: &ProvidersView) -> Option<DropdownSidePanel> {
    let supported = &providers.state.active_reasoning_levels;
    if supported.is_empty() && !providers.state.ready {
        return None;
    }
    let active = providers.state.active_reasoning_effort;
    let subtitle = (!providers.state.active_model.is_empty())
        .then(|| providers::active_model_display(&providers.state));
    let mut items = Vec::new();
    if !supported.is_empty() {
        items.push(reasoning_item(None, "auto", active));
        for &effort in supported {
            items.push(reasoning_item(Some(effort), reasoning_key(effort), active));
        }
    }
    let footer_picker = providers.state.ready.then(|| permissions_picker(providers));
    Some(DropdownSidePanel {
        title: "Thinking Level".to_owned(),
        subtitle,
        items,
        footer_picker,
    })
}

fn permission_mode_meta(mode: PermissionMode) -> (&'static str, &'static str, &'static str) {
    match mode {
        PermissionMode::Supervised => (
            "Supervised",
            "Ask before commands and file changes.",
            "lock",
        ),
        PermissionMode::AutoAcceptEdits => (
            "Auto-accept edits",
            "Auto-approve edits, ask before other actions.",
            "pencil",
        ),
        PermissionMode::Auto => (
            "Auto",
            "Supported agents approve routine actions; others ask.",
            "shield-check",
        ),
        PermissionMode::FullAccess => (
            "Full access",
            "Allow commands and edits without prompts.",
            "shield-off",
        ),
    }
}

fn permissions_picker(providers: &ProvidersView) -> DropdownSegmentPicker {
    let active = providers.state.active_permission_mode;
    let supported = &providers.state.active_permission_modes;
    let options = PermissionMode::ALL
        .into_iter()
        .map(|mode| {
            let (label, description, icon) = permission_mode_meta(mode);
            let allowed = supported.is_empty() || supported.contains(&mode);
            DropdownSegmentOption {
                id: format!("permission-mode-{}", mode.as_str()),
                label: label.to_owned(),
                description: description.to_owned(),
                icon: icon.to_owned(),
                active: active == mode,
                disabled: !allowed,
                service: SERVICE.to_owned(),
                plugin_id: ID.to_owned(),
                action_id: "set_permission_mode".to_owned(),
                payload: json!({ "mode": mode }),
            }
        })
        .collect();
    DropdownSegmentPicker {
        title: "Permissions".to_owned(),
        options,
    }
}

fn permission_dropdown_items(providers: &ProvidersView) -> Vec<DropdownItem> {
    let active = providers.state.active_permission_mode;
    let supported = &providers.state.active_permission_modes;
    PermissionMode::ALL
        .into_iter()
        .map(|mode| {
            let (label, description, icon) = permission_mode_meta(mode);
            let allowed = supported.is_empty() || supported.contains(&mode);
            DropdownItem {
                id: format!("composer-perm-{}", mode.as_str()),
                label: label.to_owned(),
                subtitle: Some(description.to_owned()),
                icon: Some(icon.to_owned()),
                badge: None,
                group: None,
                group_icon: None,
                subgroup: None,
                subgroup_icon: None,
                divider: MenuDivider::None,
                active: active == mode,
                disabled: !allowed,
                tone: UiTone::Default,
                service: SERVICE.to_owned(),
                plugin_id: ID.to_owned(),
                action_id: "set_permission_mode".to_owned(),
                payload: json!({ "mode": mode }),
                pin: None,
            }
        })
        .collect()
}

fn reasoning_key(effort: ReasoningEffort) -> &'static str {
    match effort {
        ReasoningEffort::Off => "off",
        ReasoningEffort::Low => "low",
        ReasoningEffort::Medium => "medium",
        ReasoningEffort::High => "high",
        ReasoningEffort::Extra => "extra",
    }
}

fn reasoning_item(
    effort: Option<ReasoningEffort>,
    key: &str,
    active: Option<ReasoningEffort>,
) -> DropdownItem {
    DropdownItem {
        id: format!("reasoning-level-{key}"),
        label: providers::reasoning_label(effort).to_owned(),
        subtitle: None,
        icon: None,
        badge: None,
        group: None,
        group_icon: None,
        subgroup: None,
        subgroup_icon: None,
        divider: MenuDivider::None,
        active: active == effort,
        disabled: false,
        tone: UiTone::Default,
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "set_reasoning".to_owned(),
        payload: json!({ "reasoning_effort": effort }),
        pin: None,
    }
}

pub(super) fn starters() -> UiNode {
    let entries = [
        (
            "starter-git",
            "git-branch",
            "Inspect changes",
            "Inspect this workspace structure, git branch, and recent changes, then summarize what this project does.",
        ),
        (
            "starter-arch",
            "layers",
            "Map architecture",
            "Explore the key source files in this workspace and give me a concise architectural overview.",
        ),
        (
            "starter-tests",
            "terminal",
            "Run test suite",
            "Run the project's test or check suite using run_command and report the results.",
        ),
    ];
    let chips = entries
        .iter()
        .map(|(id, icon, label, prompt)| {
            Action::new(id, SERVICE, "send_quick_prompt")
                .icon(icon)
                .label(label)
                .variant(ButtonVariant::Secondary)
                .payload(json!({ "prompt": prompt }))
                .build()
        })
        .collect();
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            justify: Some(Justify::Center),
            align: Some(Align::Center),
            gap: Some(8),
            padding_y: Some(4),
            ..NodeStyle::default()
        },
        chips,
    )
}

