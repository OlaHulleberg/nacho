use nacho_contracts::llm::{PermissionMode, ReasoningEffort, ReasoningOption};
use nacho_contracts::runtime::RuntimeReadiness;
use nacho_contracts::ui::{
    Align, Axis, ButtonVariant, ComposerBinding, DropdownAction, DropdownItem, DropdownPin,
    DropdownSegmentOption, DropdownSegmentPicker, DropdownSidePanel, Justify, MenuDivider, MenuPlacement, NodeStyle, SubmitPreview, SuggestGroup,
    OverflowMode, TextSize, UiActionTarget, UiFormFactor, UiInput, UiMediaRule, UiNode, UiTone,
};
use serde_json::json;

use crate::manifest::{ID, SERVICE};
use crate::nodes::{self, Action, Dropdown};
use crate::projects::{self, ProjectsView};
use crate::providers::{self, ProvidersView};
use crate::runtime::{self, RuntimeView};

pub(super) fn hero(
    composer: ComposerData<'_>,
    studio: &crate::state::StudioState,
    extra: Vec<UiNode>,
    compact: bool,
    form_factor: UiFormFactor,
) -> UiNode {
    let phone = compact && form_factor == UiFormFactor::Mobile;
    let welcome = nodes::centered(782, 0, vec![crate::art::welcome(studio)]);
    let preview = submit_preview(super::preview_stream(studio.selected_session_id.as_deref()));
    let intro = nodes::boxed(
        NodeStyle {
            padding_x: Some(24),
            animation: Some(nodes::fade_in()),
            submit_preview: Some(preview),
            min_viewport_height: Some(520),
            overflow: phone.then_some(OverflowMode::Hidden),
            justify: phone.then_some(Justify::Center),
            ..Default::default()
        },
        vec![welcome],
    );
    let intro = if compact && !phone {
        nodes::boxed(
            NodeStyle {
                flex_grow: Some(1),
                justify: Some(Justify::Center),
                overflow: Some(OverflowMode::Hidden),
                ..Default::default()
            },
            vec![intro],
        )
    } else {
        intro
    };
    nodes::boxed(
        NodeStyle {
            flex_grow: Some(1),
            justify: Some(Justify::Center),
            ..Default::default()
        },
        vec![intro, super::dock(composer, extra)],
    )
}

fn submit_preview(replacement: UiNode) -> Box<SubmitPreview> {
    Box::new(SubmitPreview {
        service: SERVICE.to_owned(),
        action_id: "send_prompt".to_owned(),
        field_id: "prompt".to_owned(),
        text_id: crate::events::PREVIEW_TEXT_ID.to_owned(),
        skip_prefix: Some("/".to_owned()),
        replacement,
    })
}

pub(super) fn pending_slot(data: ComposerData<'_>) -> UiNode {
    let message = if data.running {
        nodes::row(
            8,
            vec![
                nodes::bold("Follow-up", TextSize::Xs, UiTone::Muted),
                UiNode::SelectableText {
                    id: crate::events::PREVIEW_TEXT_ID.into(),
                    value: String::new(),
                    size: TextSize::Sm,
                    tone: UiTone::Default,
                },
            ],
        )
    } else {
        crate::events::preview_message()
    };
    let preview = UiNode::Scroll {
        id: "pending-preview".into(),
        style: NodeStyle {
            max_height: Some(120),
            animation: data.running.then(nodes::slide_up),
            ..Default::default()
        },
        mode: nacho_contracts::ui::ScrollMode::Standard,
        on_near_start: None,
        on_near_end: None,
        children: vec![nodes::centered(782, 0, vec![message])],
    };
    nodes::boxed(
        NodeStyle {
            key: Some(format!("pending-slot-{:?}", data.providers.session_id)),
            submit_preview: Some(submit_preview(preview)),
            ..Default::default()
        },
        Vec::new(),
    )
}

#[derive(Clone, Copy)]
pub(super) struct ComposerData<'a> {
    pub(super) form_factor: UiFormFactor,
    pub(super) input: UiInput,
    pub(super) context: &'a str,
    pub(super) runtimes: &'a RuntimeView,
    pub(super) providers: &'a ProvidersView,
    pub(super) projects: Option<&'a ProjectsView>,
    pub(super) suggest: &'a [SuggestGroup],
    pub(super) running: bool,
    pub(super) attachment_scope: Option<&'a str>,
}

fn touch_controls(form_factor: UiFormFactor, input: UiInput) -> bool {
    form_factor == UiFormFactor::Mobile || input == UiInput::Touch
}

pub(super) fn composer_surface(data: ComposerData<'_>) -> UiNode {
    let state = &data.providers.state;
    let supports_attachments = state.ready && state.active_supports_vision;
    let attachment_scope = data.attachment_scope.map(str::to_owned);
    let attachment_hint = match (attachment_scope.is_some(), supports_attachments) {
        (true, true) => "Attach images or upload files where supported",
        (true, false) => "File uploads only. Choose a vision model for images.",
        (false, true) => "Attach images only (PNG, JPEG, WebP or GIF up to 10 MB)",
        (false, false) => "Choose a vision model to attach images",
    };
    let touch = touch_controls(data.form_factor, data.input);
    let placeholder = super::suggest::placeholder(data.running, touch, data.suggest);
    let voice = &data.providers.voice;
    let native = state.ready && state.active_supports_audio == Some(true)
        && voice.mode == nacho_contracts::voice::VoiceMode::Auto;
    let card = UiNode::Composer {
        field_id: "prompt".to_owned(),
        placeholder: placeholder.to_owned(),
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "send_prompt".to_owned(),
        supports_audio: native,
        dictation: voice.dictation.as_ref().filter(|_| !native).cloned().map(Box::new),
        supports_attachments,
        attachment_scope,
        attachment_hint: Some(attachment_hint.into()),
        bottom_left: composer_left(data.providers),
        bottom_right: composer_right(data.running, touch, data.providers),
        suggest: data.suggest.to_vec(),
        submit_bindings: running_bindings(data.running, data.providers.session_id.as_deref()),
    };
    let strip = context_strip(data.runtimes, data.projects, data.context);
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            key: Some(match &data.providers.session_id {
                Some(id) => format!("composer-thread-{id}"),
                None => "composer-draft".into(),
            }),
            gap: Some(8),
            media: composer_spacing(),
            ..NodeStyle::default()
        },
        vec![card, strip],
    )
}

fn composer_spacing() -> Vec<UiMediaRule> {
    vec![
        UiMediaRule {
            max_width: Some(599),
            gap: Some(2),
            ..Default::default()
        },
        UiMediaRule {
            max_height: Some(479),
            gap: Some(0),
            ..Default::default()
        },
    ]
}

fn running_bindings(running: bool, session_id: Option<&str>) -> Option<Vec<ComposerBinding>> {
    running.then(|| {
        vec![
            ComposerBinding {
                chord: "Enter".to_owned(),
                target: UiActionTarget {
                    service: SERVICE.to_owned(),
                    plugin_id: ID.to_owned(),
                    action_id: "send_prompt".to_owned(),
                    payload: json!({ "session_id": session_id, "followup_mode": "steer" }),
                },
                label: "Steer current turn".to_owned(),
            },
            ComposerBinding {
                chord: "Tab".to_owned(),
                target: UiActionTarget {
                    service: SERVICE.to_owned(),
                    plugin_id: ID.to_owned(),
                    action_id: "send_prompt".to_owned(),
                    payload: json!({ "session_id": session_id, "followup_mode": "queue" }),
                },
                label: "Queue follow-up".to_owned(),
            },
        ]
    })
}

fn composer_left(providers: &ProvidersView) -> Vec<UiNode> {
    let items = model_choice_items(providers, "composer-model");
    if items.is_empty() {
        return Vec::new();
    }
    let (label, effort) = providers::model_trigger_labels(&providers.state);
    let icon = providers::active_provider_icon(&providers.state);
    let model = Dropdown::new("composer-model-dd", label.as_str())
        .subtitle(effort)
        .icon(icon.as_deref().unwrap_or("sparkles"))
        .placement(MenuPlacement::Top)
        .search("Search models…")
        .header_action(model_refresh_action(providers))
        .on_open_action(model_sync_stale_action(providers))
        .rail_action(model_configure_action())
        .items(items)
        .side_panel(reasoning_side_panel(providers))
        .build();
    vec![model]
}

fn composer_right(running: bool, touch: bool, providers: &ProvidersView) -> Vec<UiNode> {
    let mut controls = Vec::new();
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
    if running {
        controls.push(
            Action::new("conv-stop", SERVICE, "stop_turn")
                .icon("square")
                .tooltip("Stop generating")
                .payload(json!({ "session_id": providers.session_id }))
                .variant(ButtonVariant::CircleStop)
                .build(),
        );
        if !providers.state.ready {
            return controls;
        }
    } else if !providers.state.ready {
        controls.push(
            Action::new("composer-connect-model", "service.ui.shell", "set_view")
                .label("Connect a model")
                .variant(ButtonVariant::Primary)
                .payload(json!({ "view": "settings", "tab": "agents" }))
                .build(),
        );
        return controls;
    }
    let tooltip = match (touch, running) {
        (true, _) => "Send message",
        (_, true) => "Steer (Enter) · Hold for options",
        _ => "Send message (Enter)",
    };
    let mut send = Action::new("conv-send", SERVICE, "send_prompt")
        .icon("arrow-up")
        .tooltip(tooltip)
        .variant(ButtonVariant::CircleSend)
        .fields(&["prompt"]);
    if running {
        let session_id = providers.session_id.as_deref();
        send = send.payload(json!({ "session_id": session_id, "followup_mode": "steer" }))
            .hold_menu(send_hold_items(session_id));
    }
    controls.push(send.build());
    controls
}

fn send_hold_items(session_id: Option<&str>) -> Vec<DropdownItem> {
    [
        ("steer", "Steer", "compass", "Add to the current turn", UiTone::Accent),
        ("queue", "Queue", "clock", "Send when this turn ends", UiTone::Default),
        ("hold", "Hold", "pause", "Keep until you change it", UiTone::Default),
        ("interrupt", "Interrupt", "zap", "Stop this turn and send now", UiTone::Warning),
    ].into_iter().map(|(mode, label, icon, subtitle, tone)| {
        DropdownItem {
            id: format!("conv-send-{mode}"),
            label: label.into(),
            subtitle: Some(subtitle.into()),
            icon: Some(icon.into()),
            tone,
            active: mode == "steer",
            divider: if mode == "interrupt" { MenuDivider::Before } else { MenuDivider::default() },
            service: SERVICE.into(),
            plugin_id: ID.into(),
            action_id: "send_prompt".into(),
            payload: json!({ "session_id": session_id, "followup_mode": mode }),
            disabled: false,
            badge: None,
            group: None,
            group_icon: None,
            subgroup: None,
            subgroup_icon: None,
            detail: None,
            pin: None,
        }
    }).collect()
}

pub(super) fn context_strip(
    runtimes: &RuntimeView,
    projects: Option<&ProjectsView>,
    context: &str,
) -> UiNode {
    let project = projects.and_then(|view| view.active.as_ref());
    let mut left = vec![
        Dropdown::new("composer-runtime-dd", runtimes.active.label.as_str())
            .icon(runtime::icon(&runtimes.active))
            .placement(MenuPlacement::Top)
            .items(runtime_items(runtimes, project))
            .build(),
    ];
    if let Some(projects) = projects {
        let (ws_label, ws_icon) = match projects.active.as_ref() {
            Some(project) => (project.name.as_str(), projects::workspace_icon(project)),
            None => ("No workspace", "globe"),
        };
        left.push(
            Dropdown::new("composer-project-dd", ws_label)
                .icon(ws_icon)
                .placement(MenuPlacement::Top)
                .items(project_items(projects))
                .build(),
        );
    }
    if project.is_some_and(projects::is_repo_only)
        && !runtimes
            .list
            .runtimes
            .iter()
            .any(|target| runtime::runtime_can_open(target, project))
    {
        left.push(nodes::text(
            "Remote runtime required",
            TextSize::Xs,
            UiTone::Warning,
        ));
    }
    let readout = match context {
        "Enter to send" | "" => "0% context",
        value => value,
    };
    let selectors = nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            flex_grow: Some(1),
            align: Some(Align::Center),
            gap: Some(4),
            ..Default::default()
        },
        left,
    );
    nodes::boxed(
        context_style(runtimes, projects.is_some(), readout),
        vec![selectors, context_strip_right(runtimes, readout)],
    )
}

fn context_style(runtimes: &RuntimeView, has_projects: bool, readout: &str) -> NodeStyle {
    let passive = !has_projects
        && runtimes.active.readiness == RuntimeReadiness::Ready
        && runtimes
            .list
            .runtimes
            .iter()
            .all(|entry| entry.id == runtimes.active.id)
        && readout == "0% context";
    NodeStyle {
        axis: Axis::Horizontal,
        padding_x: Some(4),
        align: Some(Align::Center),
        justify: Some(Justify::Between),
        gap: Some(8),
        media: vec![
            UiMediaRule {
                max_width: Some(599),
                padding_x: Some(0),
                gap: Some(4),
                ..Default::default()
            },
            UiMediaRule {
                max_height: Some(479),
                hidden: passive.then_some(true),
                ..Default::default()
            },
        ],
        ..NodeStyle::default()
    }
}

fn context_strip_right(runtimes: &RuntimeView, context: &str) -> UiNode {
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
    nodes::text(context, TextSize::Xs, UiTone::Muted)
}

fn runtime_items(
    runtimes: &RuntimeView,
    project: Option<&nacho_contracts::projects::ProjectInfo>,
) -> Vec<DropdownItem> {
    runtimes
        .list
        .runtimes
        .iter()
        .map(|target| {
            let disabled = !runtime::runtime_can_open(target, project);
            DropdownItem {
                id: format!("composer-runtime-{}", target.id),
                label: target.label.clone(),
                subtitle: Some(if disabled {
                    format!("{} · requires a local folder", target.description)
                } else {
                    target.description.clone()
                }),
                icon: Some(runtime::icon(target).to_owned()),
                badge: None,
                group: None,
                group_icon: None,
                subgroup: None,
                subgroup_icon: None,
                detail: None,
                divider: MenuDivider::None,
                active: target.id == runtimes.active.id,
                disabled,
                tone: UiTone::Default,
                service: SERVICE.to_owned(),
                plugin_id: ID.to_owned(),
                action_id: "set_runtime".to_owned(),
                payload: json!({ "runtime_id": &target.id }),
                pin: None,
            }
        })
        .collect()
}

fn project_items(projects: &ProjectsView) -> Vec<DropdownItem> {
    let mut items = vec![no_workspace_item(projects.active.is_none())];
    for (idx, project) in projects.projects.iter().enumerate() {
        items.push(DropdownItem {
            id: format!("composer-project-{}", project.id),
            label: project.name.clone(),
            subtitle: Some(projects::workspace_picker_subtitle(project)),
            icon: Some(projects::workspace_icon(project).into()),
            badge: project
                .git_branch
                .clone()
                .or_else(|| projects::is_repo_only(project).then(|| "Cloud".to_owned())),
            group: None,
            group_icon: None,
            subgroup: None,
            subgroup_icon: None,
            detail: None,
            divider: if idx == 0 {
                MenuDivider::Before
            } else {
                MenuDivider::None
            },
            active: Some(&project.id) == projects.active.as_ref().map(|item| &item.id),
            disabled: projects::is_unavailable(project),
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
        detail: None,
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
        label: "Manage workspaces…".to_owned(),
        subtitle: None,
        icon: Some("sliders-horizontal".to_owned()),
        badge: None,
        group: None,
        group_icon: None,
        subgroup: None,
        subgroup_icon: None,
        detail: None,
        divider: MenuDivider::Before,
        active: false,
        disabled: false,
        tone: UiTone::Default,
        service: "service.ui.shell".to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "set_view".to_owned(),
        payload: json!({ "view": "settings", "tab": "workspaces" }),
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
            let pinned =
                providers::is_pinned(&providers.pinned, &choice.provider_id, &choice.model);
            let payload = json!({
                "provider_id": &choice.provider_id,
                "model": &choice.model,
                "session_id": &providers.session_id,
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
                detail: Some(nacho_contracts::ui::DropdownItemDetail {
                    identifier: Some(choice.model.clone()),
                    tags: choice.tags,
                    ..Default::default()
                }),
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
    (
        Some(choice.provider_label.clone()),
        icon.clone(),
        None,
        None,
    )
}

fn model_refresh_action(providers: &ProvidersView) -> Option<DropdownAction> {
    if !providers.state.ready {
        return None;
    }
    Some(DropdownAction {
        id: "composer-model-refresh".to_owned(),
        icon: "refresh-cw".to_owned(),
        tooltip: "Refresh models".to_owned(),
        spin_while_pending: true,
        keep_open: true,
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "refresh_models".to_owned(),
        payload: json!({}),
    })
}

fn model_sync_stale_action(providers: &ProvidersView) -> Option<DropdownAction> {
    if !providers.state.ready {
        return None;
    }
    Some(DropdownAction {
        id: "composer-model-sync-stale".to_owned(),
        icon: "refresh-cw".to_owned(),
        tooltip: "Sync models".to_owned(),
        spin_while_pending: false,
        keep_open: true,
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "sync_stale_models".to_owned(),
        payload: json!({}),
    })
}

fn model_configure_action() -> DropdownAction {
    DropdownAction {
        id: "composer-model-configure".to_owned(),
        icon: "sliders-horizontal".to_owned(),
        tooltip: "Configure agents...".to_owned(),
        spin_while_pending: false,
        keep_open: false,
        service: "service.ui.shell".to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "set_view".to_owned(),
        payload: json!({ "view": "settings", "tab": "agents" }),
    }
}

pub(crate) fn reasoning_side_panel(providers: &ProvidersView) -> Option<DropdownSidePanel> {
    if !providers.state.ready {
        return None;
    }
    let supported = &providers.state.active_reasoning_levels;
    let supported_options = &providers.state.active_reasoning_options;
    let items = if supported.is_empty() && supported_options.is_empty() {
        permission_dropdown_items(providers)
    } else {
        let active = providers.state.active_reasoning_effort;
        let active_value = providers.state.active_reasoning_effort_value.as_deref();
        let session = providers.session_id.as_deref();
        let mut items = Vec::new();
        if !supported_options.is_empty() {
            for (index, option) in supported_options.iter().enumerate() {
                items.push(native_reasoning_item(
                    index,
                    option,
                    active,
                    active_value,
                    session,
                ));
            }
        } else {
            for &effort in supported {
                items.push(reasoning_item(
                    effort,
                    reasoning_key(effort),
                    active,
                    active_value,
                    session,
                ));
            }
        }
        items
    };
    Some(DropdownSidePanel {
        title: "Current model".to_owned(),
        subtitle: Some(providers::active_model_display(&providers.state)),
        items,
        footer_picker: speed_picker(providers),
    })
}

fn speed_picker(providers: &ProvidersView) -> Option<DropdownSegmentPicker> {
    let state = &providers.state;
    let tiers = providers::service_tiers(state);
    if tiers.len() < 2 {
        return None;
    }
    let active = providers::selected_tier_index(state);
    let options = tiers
        .iter()
        .enumerate()
        .map(|(index, tier)| {
            let icon = match index {
                0 => "clock",
                1 => "zap",
                _ => "sparkles",
            };
            DropdownSegmentOption {
                id: format!("composer-speed-{index}"),
                label: tier.label.clone(),
                description: tier.description.clone(),
                icon: icon.into(),
                active: active == index,
                disabled: false,
                service: SERVICE.into(),
                plugin_id: ID.into(),
                action_id: "set_service_tier".into(),
                payload: json!({
                    "session_id": providers.session_id,
                    "provider_id": state.active_provider_id,
                    "model": state.active_model,
                    "service_tier": tier.id,
                }),
            }
        })
        .collect();
    Some(DropdownSegmentPicker {
        title: "Speed · Fast may cost more".into(),
        options,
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
                detail: None,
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
    effort: ReasoningEffort,
    key: &str,
    active_effort: Option<ReasoningEffort>,
    active_value: Option<&str>,
    session_id: Option<&str>,
) -> DropdownItem {
    DropdownItem {
        id: format!("reasoning-level-{key}"),
        label: providers::reasoning_label(Some(effort)).to_owned(),
        subtitle: None,
        icon: None,
        badge: None,
        group: None,
        group_icon: None,
        subgroup: None,
        subgroup_icon: None,
        detail: None,
        divider: MenuDivider::None,
        active: active_value.is_none() && active_effort == Some(effort),
        disabled: false,
        tone: UiTone::Default,
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "set_reasoning".to_owned(),
        payload: json!({ "reasoning_effort": effort, "session_id": session_id }),
        pin: None,
    }
}

fn native_reasoning_item(
    index: usize,
    option: &ReasoningOption,
    active_effort: Option<ReasoningEffort>,
    active_value: Option<&str>,
    session_id: Option<&str>,
) -> DropdownItem {
    let active = active_value == Some(option.value.as_str())
        || active_value.is_none()
            && active_effort.is_some()
            && active_effort == option.effort;
    DropdownItem {
        id: format!("reasoning-level-native-{index}"),
        label: option.label().to_owned(),
        subtitle: None,
        icon: None,
        badge: None,
        group: None,
        group_icon: None,
        subgroup: None,
        subgroup_icon: None,
        detail: None,
        divider: MenuDivider::None,
        active,
        disabled: false,
        tone: UiTone::Default,
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "set_reasoning".to_owned(),
        payload: json!({
            "reasoning_effort": option.effort,
            "reasoning_effort_value": option.value,
            "session_id": session_id,
        }),
        pin: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picker_distinguishes_repositories_from_missing_folders() {
        let repo = nacho_contracts::projects::ProjectInfo {
            id: "repo".into(),
            name: "Demo".into(),
            root_path: String::new(),
            remote_url: Some("ssh://host/team/demo.git".into()),
            git_branch: None,
            changed_count: 0,
        };
        let missing = nacho_contracts::projects::ProjectInfo {
            id: "missing".into(),
            remote_url: None,
            ..repo.clone()
        };
        let projects = ProjectsView {
            projects: vec![repo.clone(), missing],
            active: Some(repo),
        };
        let items = project_items(&projects);
        assert_eq!(items[1].icon.as_deref(), Some("git-branch"));
        assert_eq!(items[1].subtitle.as_deref(), Some("host/team/demo"));
        assert_eq!(items[1].badge.as_deref(), Some("Cloud"));
        assert!(!items[1].disabled);
        assert_eq!(items[2].icon.as_deref(), Some("globe"));
        assert!(items[2].disabled);
        assert!(items[2].subtitle.as_deref().is_some_and(|s| !s.is_empty()));
        let view = RuntimeView {
            active: runtime::default_target(),
            list: runtime::fallback_list(),
        };
        assert!(runtime_items(&view, projects.active.as_ref())[0].disabled);
        let strip = context_strip(&view, Some(&projects), "");
        assert!(json!(strip).to_string().contains("Remote runtime required"));
    }

    #[test]
    fn short_viewports_collapse_only_passive_context() {
        let mut runtimes = RuntimeView {
            active: runtime::default_target(),
            list: runtime::fallback_list(),
        };
        let collapsed = |view: &RuntimeView, projects: Option<&ProjectsView>, context: &str| {
            let UiNode::Box { style, .. } = context_strip(view, projects, context) else {
                unreachable!()
            };
            style
                .media
                .iter()
                .any(|rule| rule.max_height == Some(479) && rule.hidden == Some(true))
        };
        assert!(collapsed(&runtimes, None, "0% context"));
        assert!(!collapsed(&runtimes, None, "<1% context"));
        let projects = ProjectsView {
            projects: vec![],
            active: None,
        };
        assert!(!collapsed(&runtimes, Some(&projects), ""));
        runtimes.active.readiness = RuntimeReadiness::NeedsAuth;
        runtimes.active.connect_action = Some("connect".into());
        assert!(!collapsed(&runtimes, None, "Enter to send"));
        runtimes.active = runtime::default_target();
        let mut other = runtime::default_target();
        other.id = "another".into();
        runtimes.list.runtimes.push(other);
        assert!(!collapsed(&runtimes, None, "0% context"));
    }
}

#[cfg(test)]
mod hold_tests {
    use super::*;

    #[test]
    fn running_hints_follow_input_and_form_factor() {
        for (form, input, touch) in [
            (UiFormFactor::Desktop, UiInput::Touch, true),
            (UiFormFactor::Mobile, UiInput::Pointer, true),
            (UiFormFactor::Desktop, UiInput::Pointer, false),
        ] {
            let hint = super::super::suggest::placeholder(true, touch_controls(form, input), &[]);
            assert_eq!(hint.contains("Enter"), !touch);
            assert_eq!(hint.contains("Tab"), !touch);
            assert_eq!(hint.contains("hold send"), touch);
        }
    }

    #[test]
    fn running_actions_preserve_stop_and_bind_each_alternative() {
        let mut state = providers::fallback();
        state.ready = true;
        let providers = ProvidersView {
            state,
            voice: Default::default(),
            session_id: Some("thread".into()),
            pinned: Vec::new(),
            engine: None,
        };
        for touch in [true, false] {
            let controls = composer_right(true, touch, &providers);
            assert!(matches!(&controls[1], UiNode::ActionButton {
                id, variant: ButtonVariant::CircleStop, ..
            } if id == "conv-stop"));
            let Some(UiNode::ActionButton { id, payload, field_ids, hold_menu, tooltip, .. }) = controls.last() else {
                unreachable!()
            };
            assert_eq!(id, "conv-send");
            assert_eq!(field_ids, &["prompt"]);
            assert_eq!(payload["followup_mode"], "steer");
            assert_eq!(tooltip.as_deref().is_some_and(|s| s.contains("Enter")), !touch);
            check_items(hold_menu);
        }
    }

    fn check_items(hold_menu: &[DropdownItem]) {
        assert_eq!(hold_menu.len(), 4);
        for (item, mode) in hold_menu.iter().zip(["steer", "queue", "hold", "interrupt"]) {
            assert_eq!(item.payload, json!({"session_id":"thread","followup_mode":mode}));
            assert_eq!(item.active, mode == "steer");
            assert_eq!(item.action_id, "send_prompt");
            assert_eq!(item.service, SERVICE);
            assert_eq!(item.plugin_id, ID);
        }
    }
}
