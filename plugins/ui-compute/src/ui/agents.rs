use nacho_contracts::acp_remote::{
    AcpAuthState, AcpHarnessProfile, AcpHarnessVersionStatus, AcpUpdatePhase, ListAcpRemoteRes,
};
use nacho_contracts::agent::AgentEngineDescriptor;
use nacho_contracts::providers::ProviderPreset;
use nacho_contracts::runtime::ListRuntimesRes;
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, Justify, NodeStyle, SurfaceBg, TextSize, UiNode, UiTone,
};
use serde_json::json;

use crate::manifest::{ID, UI_SERVICE};
use crate::model::{ComputeView, is_multi_provider_harness, provider_ready};
use crate::state::{ActiveSheet, ComputeUiState};
use crate::ui::integrations;
use crate::ui::primitives::{
    Btn, SegItem, bold, bold_truncated, boxed, feedback_box, hrow, icon_badge, input_with_action,
    segmented, text, vcol,
};

pub(crate) fn render(view: &ComputeView, ui_state: &ComputeUiState) -> Option<UiNode> {
    let count = view.agent_count();
    if count == 0 {
        return None;
    }
    let mut rows = Vec::new();
    if let Some(engine) = &view.engine {
        rows.push(engine_row(view, ui_state, engine));
    }
    if let Some(acp) = &view.acp {
        for harness in &acp.harnesses {
            rows.push(harness_row(view, ui_state, acp, harness));
        }
    }
    Some(vcol(0, rows))
}

pub(crate) fn standalone_providers_section(
    view: &ComputeView,
    ui_state: &ComputeUiState,
) -> Option<UiNode> {
    let apis = view.api_providers();
    if apis.is_empty() {
        return None;
    }
    let ready_count = apis.iter().filter(|p| provider_ready(p)).count();
    let head = section_bar(
        "Model providers",
        &format!("{ready_count} of {} configured", apis.len()),
    );
    let mut nodes = vec![head];
    nodes.extend(api_provider_blocks(view, ui_state));
    Some(vcol(10, nodes))
}

fn section_bar(title: &str, right: &str) -> UiNode {
    boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            padding_y: Some(6),
            border: Some(BorderSide::Bottom),
            ..NodeStyle::default()
        },
        vec![
            bold(title, TextSize::Sm, UiTone::Default),
            text(right, TextSize::Xs, UiTone::Muted),
        ],
    )
}

fn engine_row(
    view: &ComputeView,
    ui_state: &ComputeUiState,
    engine: &AgentEngineDescriptor,
) -> UiNode {
    let ready_count = view.ready_api_providers().len();
    let ready = ready_count > 0;
    let expanded = ui_state.expanded_agent.as_deref() == Some("engine");
    let runtime_label = view
        .default_runtime()
        .map_or_else(|| "This machine".to_owned(), |r| r.label.clone());
    let prov_text = match ready_count {
        0 => "Needs a model".to_owned(),
        1 => "1 model provider".to_owned(),
        n => format!("{n} model providers"),
    };
    let has_providers = !view.api_providers().is_empty();
    let subtitle = if !has_providers {
        "Needs a model · Enable a model provider in Plugins".to_owned()
    } else if ready {
        format!("{prov_text} · Runs on {runtime_label}")
    } else {
        prov_text
    };
    let connect = (!ready && has_providers && !expanded).then(|| {
        Btn::ui("agents-connect-model", "toggle_expand_agent")
            .label("Connect")
            .variant(ButtonVariant::Primary)
            .payload(json!({"id":"engine"}))
            .build()
    });
    let dot_tone = if ready {
        UiTone::Success
    } else {
        UiTone::Muted
    };
    let header = agent_row_header(AgentRowSpec {
        id: "engine",
        icon: &engine.icon,
        label: &engine.label,
        subtitle: &subtitle,
        dot_tone,
        expanded,
        trailing: connect,
    });
    disclosure(
        "engine",
        "toggle_expand_agent",
        header,
        expanded.then(|| engine_expanded_panel(view, ui_state)),
    )
}

fn engine_expanded_panel(view: &ComputeView, ui_state: &ComputeUiState) -> UiNode {
    let mut children = Vec::new();
    if let Some(runtimes) = &view.runtimes
        && !runtimes.runtimes.is_empty()
    {
        children.push(engine_runs_on_row(runtimes));
    }
    if !view.api_providers().is_empty() {
        children.push(bold("Model providers", TextSize::Xs, UiTone::Muted));
        children.extend(api_provider_blocks(view, ui_state));
    } else {
        children.push(text(
            "Enable a model provider in Plugins to connect a model.",
            TextSize::Xs,
            UiTone::Muted,
        ));
    }
    inline_panel(children)
}

fn engine_runs_on_row(runtimes: &ListRuntimesRes) -> UiNode {
    let items: Vec<SegItem> = runtimes
        .runtimes
        .iter()
        .map(|rt| {
            SegItem::ui(
                format!("agents-rt-{}", rt.id),
                &rt.label,
                rt.id == runtimes.default_runtime_id,
                "set_default_runtime",
                json!({ "runtime_id": rt.id }),
            )
        })
        .collect();
    hrow(
        12,
        Justify::Between,
        vec![
            bold("Runs on", TextSize::Xs, UiTone::Muted),
            segmented(items),
        ],
    )
}

fn api_provider_blocks(view: &ComputeView, ui_state: &ComputeUiState) -> Vec<UiNode> {
    let mut blocks = Vec::new();
    if let Some(fb) = &ui_state.provider_feedback {
        blocks.push(feedback_box(&fb.message, fb.is_error));
    }
    let all = view.api_providers();
    let connected: Vec<&ProviderPreset> = all.iter().copied().filter(|p| provider_ready(p)).collect();
    let available: Vec<&ProviderPreset> =
        all.iter().copied().filter(|p| !provider_ready(p)).collect();
    if !connected.is_empty() {
        let rows = connected
            .iter()
            .map(|p| api_provider_row(p, true, ui_state))
            .collect();
        blocks.push(card_group(rows));
    }
    if !available.is_empty() {
        let rows = available
            .iter()
            .map(|p| api_provider_row(p, false, ui_state))
            .collect();
        if connected.is_empty() {
            blocks.push(card_group(rows));
        } else {
            blocks.push(UiNode::Collapsible {
                id: "agents-available-providers".to_owned(),
                title: format!("Add model provider ({})", available.len()),
                subtitle: None,
                trailing: None,
                icon: Some("plus".to_owned()),
                tone: UiTone::Muted,
                default_open: false,
                live: false,
                children: vec![card_group(rows)],
            });
        }
    }
    blocks
}

fn card_group(rows: Vec<UiNode>) -> UiNode {
    let mut items = Vec::new();
    for (idx, row) in rows.into_iter().enumerate() {
        if idx > 0 {
            items.push(UiNode::Divider);
        }
        items.push(row);
    }
    boxed(
        NodeStyle {
            axis: Axis::Vertical,
            bg: Some(SurfaceBg::Card),
            border: Some(BorderSide::All),
            radius: Some(10),
            ..NodeStyle::default()
        },
        items,
    )
}

fn api_provider_row(
    provider: &ProviderPreset,
    connected: bool,
    ui_state: &ComputeUiState,
) -> UiNode {
    let expanded = ui_state.expanded_api_provider.as_deref() == Some(provider.id.as_str());
    let subtitle = api_provider_subtitle(provider, connected);
    let chevron = if expanded { "chevron-down" } else { "chevron-right" };
    let left = api_provider_row_left(provider, connected, &subtitle);
    let header = UiNode::Clickable {
        id: format!("agents-api-{}", provider.id),
        style: NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            gap: Some(10),
            padding_x: Some(12),
            padding_y: Some(10),
            ..NodeStyle::default()
        },
        active: expanded,
        service: UI_SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "toggle_expand_api_provider".to_owned(),
        payload: json!({ "provider_id": provider.id }),
        children: vec![
            left,
            UiNode::Icon {
                name: chevron.to_owned(),
                size: Some(13),
                tone: UiTone::Muted,
                color: None,
            },
        ],
        context_menu: Vec::new(),
    };
    disclosure(
        &provider.id,
        "toggle_expand_api_provider",
        header,
        expanded.then(|| api_provider_editor(provider, connected)),
    )
}

fn api_provider_row_left(provider: &ProviderPreset, connected: bool, subtitle: &str) -> UiNode {
    let tone = if connected { UiTone::Default } else { UiTone::Muted };
    hrow(
        10,
        Justify::Start,
        vec![
            UiNode::StatusDot {
                tone: if connected { UiTone::Success } else { UiTone::Muted },
                size: Some(6),
            },
            UiNode::Icon {
                name: provider.icon.clone().unwrap_or_else(|| "sparkles".to_owned()),
                size: Some(14),
                tone,
                color: None,
            },
            vcol(
                1,
                vec![
                    bold(&provider.label, TextSize::Xs, UiTone::Default),
                    text(subtitle, TextSize::Xs, UiTone::Muted),
                ],
            ),
        ],
    )
}

fn api_provider_subtitle(provider: &ProviderPreset, connected: bool) -> String {
    if !connected {
        if provider.key_source != nacho_contracts::providers::KeySource::Missing {
            return "Configured · No models".to_owned();
        }
        return if provider.requires_key {
            "API key required".to_owned()
        } else {
            "Local endpoint".to_owned()
        };
    }
    let mut parts = vec![format!("{} models", provider.models.len())];
    if let Some(masked) = provider.masked_key.as_deref() {
        parts.push(masked.to_owned());
    }
    parts.join(" · ")
}

fn api_provider_editor(provider: &ProviderPreset, connected: bool) -> UiNode {
    let key_field = format!("agent-api-key-{}", provider.id);
    let url_field = format!("agent-api-url-{}", provider.id);
    let mut nodes = vec![if provider.requires_key {
        api_key_input_row(provider, &key_field, &url_field, connected)
    } else {
        api_endpoint_input_row(provider, &url_field, connected)
    }];
    if connected || provider.key_source != nacho_contracts::providers::KeySource::Missing {
        nodes.push(api_provider_connected_actions(provider, &url_field));
    }
    boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(10),
            padding_x: Some(12),
            padding_y: Some(10),
            bg: Some(SurfaceBg::Panel),
            border: Some(BorderSide::Top),
            ..NodeStyle::default()
        },
        nodes,
    )
}

fn api_key_input_row(
    provider: &ProviderPreset,
    key_field: &str,
    url_field: &str,
    connected: bool,
) -> UiNode {
    let placeholder = if connected {
        "Enter new API key to replace..."
    } else {
        "Paste API key..."
    };
    let input = UiNode::TextInput {
        field_id: key_field.to_owned(),
        placeholder: placeholder.to_owned(),
        value: String::new(),
        icon: Some("key".to_owned()),
        shortcut_hint: None,
        masked: true,
        service: UI_SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        submit_action: Some("save_api_provider".to_owned()),
    };
    let save = Btn::ui(format!("agents-api-save-{}", provider.id), "save_api_provider")
        .label(if connected { "Save" } else { "Connect" })
        .variant(if connected {
            ButtonVariant::Secondary
        } else {
            ButtonVariant::Primary
        })
        .payload(json!({ "provider_id": provider.id }))
        .fields(vec![key_field.to_owned(), url_field.to_owned()])
        .build();
    input_with_action(input, save)
}

fn api_endpoint_input_row(
    provider: &ProviderPreset,
    url_field: &str,
    connected: bool,
) -> UiNode {
    let current = provider
        .base_url_override
        .clone()
        .unwrap_or_else(|| provider.default_base_url.clone());
    let input = UiNode::TextInput {
        field_id: url_field.to_owned(),
        placeholder: provider.default_base_url.clone(),
        value: current,
        icon: Some("link".to_owned()),
        shortcut_hint: None,
        masked: false,
        service: UI_SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        submit_action: Some("save_api_provider".to_owned()),
    };
    let save = Btn::ui(format!("agents-api-save-{}", provider.id), "save_api_provider")
        .label(if connected { "Save" } else { "Connect" })
        .variant(ButtonVariant::Primary)
        .payload(json!({ "provider_id": provider.id }))
        .fields(vec![url_field.to_owned()])
        .build();
    input_with_action(input, save)
}

fn api_provider_connected_actions(provider: &ProviderPreset, url_field: &str) -> UiNode {
    let mut actions = vec![
        Btn::ui(format!("agents-api-test-{}", provider.id), "test_api_provider")
            .label("Test")
            .icon("refresh-cw")
            .variant(ButtonVariant::Secondary)
            .payload(json!({ "provider_id": provider.id }))
            .build(),
    ];
    if provider.requires_key {
        actions.push(
            Btn::ui(format!("agents-api-clear-{}", provider.id), "clear_api_provider")
                .label("Remove key")
                .icon("trash-2")
                .variant(ButtonVariant::Danger)
                .payload(json!({ "provider_id": provider.id }))
                .build(),
        );
    }
    let mut stack = vec![hrow(8, Justify::Start, actions)];
    if provider.requires_key {
        stack.push(custom_endpoint_disclosure(provider, url_field));
    }
    vcol(8, stack)
}

fn custom_endpoint_disclosure(provider: &ProviderPreset, url_field: &str) -> UiNode {
    let current = provider
        .base_url_override
        .clone()
        .unwrap_or_else(|| provider.default_base_url.clone());
    let input = UiNode::TextInput {
        field_id: url_field.to_owned(),
        placeholder: provider.default_base_url.clone(),
        value: current,
        icon: Some("link".to_owned()),
        shortcut_hint: None,
        masked: false,
        service: UI_SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        submit_action: Some("save_api_provider".to_owned()),
    };
    let save_url = Btn::ui(
        format!("agents-api-save-url-{}", provider.id),
        "save_api_provider",
    )
    .label("Save URL")
    .variant(ButtonVariant::Ghost)
    .payload(json!({ "provider_id": provider.id }))
    .fields(vec![url_field.to_owned()])
    .build();
    UiNode::Collapsible {
        id: format!("agents-api-endpoint-{}", provider.id),
        title: "Custom endpoint".to_owned(),
        subtitle: None,
        trailing: None,
        icon: None,
        tone: UiTone::Muted,
        default_open: provider.base_url_override.is_some(),
        live: false,
        children: vec![input_with_action(input, save_url)],
    }
}

fn account_label(view: &ComputeView, harness: &AcpHarnessProfile, host_label: &str) -> String {
    let auth = view.auth_for(&harness.id);
    let signed_in = auth.is_some_and(|st| st.state == AcpAuthState::SignedIn);
    if !view.active_host_ready() {
        host_requirement(view, host_label)
    } else if signed_in {
        auth.and_then(|st| st.identity.clone())
            .unwrap_or_else(|| "Signed in".to_owned())
    } else {
        match auth.map(|a| a.state) {
            Some(AcpAuthState::Error) => "Sign-in failed",
            Some(AcpAuthState::Pending) => "Sign-in pending",
            Some(AcpAuthState::SignedOut) => "Signed out",
            _ if harness.auth.is_none() => "Managed on host",
            _ => "Sign in to get started",
        }
        .to_owned()
    }
}

fn harness_row(
    view: &ComputeView,
    ui_state: &ComputeUiState,
    acp: &ListAcpRemoteRes,
    harness: &AcpHarnessProfile,
) -> UiNode {
    if is_multi_provider_harness(harness) {
        return multi_provider_harness_row(view, ui_state, acp, harness);
    }
    let auth = view.auth_for(&harness.id);
    let signed_in = auth.is_some_and(|st| st.state == AcpAuthState::SignedIn);
    let host_ready = view.active_host_ready();
    let expanded = ui_state.expanded_agent.as_deref() == Some(harness.id.as_str());
    let dot_tone = if view.agent_ready(harness) {
        UiTone::Success
    } else if auth.is_some_and(|st| st.state == AcpAuthState::Error) {
        UiTone::Danger
    } else {
        UiTone::Muted
    };
    let host_label = view
        .active_acp_host()
        .map_or_else(|| "no host".to_owned(), |h| h.label.clone());
    let auth_text = account_label(view, harness, &host_label);
    let control = harness_auth_control(ui_state, &harness.id, signed_in, host_ready);
    let version = view.version_for(&harness.id);
    let subtitle = if host_ready {
        with_version_suffix(&format!("{auth_text} · {host_label}"), version)
    } else {
        auth_text.clone()
    };
    let trailing = combine_trailing(
        harness_update_trailing(version),
        harness_row_trailing(harness, control),
    );
    let header = agent_row_header(AgentRowSpec {
        id: &harness.id,
        icon: harness.icon.as_deref().unwrap_or("terminal"),
        label: &harness.label,
        subtitle: &subtitle,
        dot_tone,
        expanded,
        trailing,
    });
    disclosure(
        &harness.id,
        "toggle_expand_agent",
        header,
        expanded.then(|| {
            let checked_note = auth.and_then(|s| s.checked_at_ms).map(format_checked_time);
            let auth_view = HarnessAuthView {
                control,
                auth_text: &auth_text,
                checked_note: checked_note.as_deref(),
            };
            harness_expanded_panel(acp, harness, &auth_view, version, view)
        }),
    )
}

pub(crate) fn host_requirement(view: &ComputeView, label: &str) -> String {
    match view.active_acp_host() {
        Some(host) if !host.enabled => format!("Enable {label} below"),
        Some(_) => format!("Connect {label} below"),
        None => "Select an agent host first".to_owned(),
    }
}

fn multi_provider_harness_row(
    view: &ComputeView,
    ui_state: &ComputeUiState,
    acp: &ListAcpRemoteRes,
    harness: &AcpHarnessProfile,
) -> UiNode {
    let host_ready = view.active_host_ready();
    let expanded = ui_state.expanded_agent.as_deref() == Some(harness.id.as_str());
    let host_label = view
        .active_acp_host()
        .map_or_else(|| "no host".to_owned(), |h| h.label.clone());
    let version = view.version_for(&harness.id);
    let (dot_tone, base_subtitle) =
        integrations::multi_provider_subtitle(view, ui_state, harness, &host_label);
    let subtitle = if host_ready {
        with_version_suffix(&base_subtitle, version)
    } else {
        host_requirement(view, &host_label)
    };
    let trailing = combine_trailing(
        harness_update_trailing(version),
        integrations::multi_provider_trailing(view, ui_state, harness, host_ready),
    );
    let header = agent_row_header(AgentRowSpec {
        id: &harness.id,
        icon: harness.icon.as_deref().unwrap_or("terminal"),
        label: &harness.label,
        subtitle: &subtitle,
        dot_tone,
        expanded,
        trailing,
    });
    disclosure(
        &harness.id,
        "toggle_expand_agent",
        header,
        expanded.then(|| {
            let mut rows =
                integrations::multi_provider_section(view, ui_state, harness, &host_label);
            if let Some(version_row) = harness_version_row(harness, version, view) {
                rows.push(version_row);
            }
            append_harness_settings_rows(&mut rows, acp, harness);
            inline_panel(rows)
        }),
    )
}

fn append_harness_settings_rows(
    rows: &mut Vec<UiNode>,
    acp: &ListAcpRemoteRes,
    harness: &AcpHarnessProfile,
) {
    if !acp.hosts.is_empty() {
        rows.push(harness_host_row(acp, harness));
    }
    rows.push(harness_toggle_row(
        &format!("compute-picker-{}", harness.id),
        "Show in model picker",
        harness.enabled,
        "toggle_harness",
        json!({ "harness_id": harness.id, "enabled": !harness.enabled }),
    ));
    if harness.launch.agent_only.is_some() {
        rows.push(text(harness.description.clone(), TextSize::Xs, UiTone::Muted));
        return;
    }
    rows.push(harness_toggle_row(
        &format!("compute-mcp-only-{}", harness.id),
        "Nacho MCP tools only",
        harness.disable_default_tools,
        "toggle_mcp_only",
        json!({
            "harness_id": harness.id,
            "disable_default_tools": !harness.disable_default_tools,
        }),
    ));
}

fn harness_auth_control(
    ui_state: &ComputeUiState,
    harness_id: &str,
    signed_in: bool,
    host_ready: bool,
) -> HarnessAuthControl {
    if signed_in {
        return HarnessAuthControl::SignedIn;
    }
    let signing_in = matches!(
        &ui_state.active_sheet,
        Some(ActiveSheet::HarnessAuth {
            harness_id: active_id,
            error: None,
            ..
        }) if active_id == harness_id
    );
    if signing_in {
        HarnessAuthControl::SigningIn
    } else {
        HarnessAuthControl::SignedOut { host_ready }
    }
}

fn harness_row_trailing(
    harness: &AcpHarnessProfile,
    control: HarnessAuthControl,
) -> Option<UiNode> {
    match control {
        HarnessAuthControl::SignedIn => None,
        HarnessAuthControl::SigningIn => Some(UiNode::Spinner {
            label: Some("Signing in...".to_owned()),
            size: Some(14),
        }),
        HarnessAuthControl::SignedOut { host_ready } => {
            Some(harness_sign_in_btn(harness, host_ready))
        }
    }
}

#[derive(Clone, Copy)]
enum HarnessAuthControl {
    SignedIn,
    SigningIn,
    SignedOut { host_ready: bool },
}

struct HarnessAuthView<'a> {
    control: HarnessAuthControl,
    auth_text: &'a str,
    checked_note: Option<&'a str>,
}

fn harness_sign_in_btn(harness: &AcpHarnessProfile, host_ready: bool) -> UiNode {
    let mut btn = Btn::ui(format!("compute-auth-{}", harness.id), "sign_in")
        .label("Sign in")
        .variant(ButtonVariant::Secondary)
        .disabled(!host_ready || harness.auth.is_none())
        .payload(json!({ "harness_id": harness.id }));
    if !host_ready {
        btn = btn.tooltip("Connect an agent host below first");
    }
    btn.build()
}

fn harness_expanded_panel(
    acp: &ListAcpRemoteRes,
    harness: &AcpHarnessProfile,
    auth: &HarnessAuthView<'_>,
    version: Option<&AcpHarnessVersionStatus>,
    view: &ComputeView,
) -> UiNode {
    let mut rows = vec![harness_auth_row(harness, auth)];
    if let Some(version_row) = harness_version_row(harness, version, view) {
        rows.push(version_row);
    }
    append_harness_settings_rows(&mut rows, acp, harness);
    inline_panel(rows)
}

fn with_version_suffix(base: &str, version: Option<&AcpHarnessVersionStatus>) -> String {
    match version.and_then(|v| v.installed_version.as_deref()) {
        Some(ver) => format!("v{ver} · {base}"),
        None => base.to_owned(),
    }
}

fn combine_trailing(first: Option<UiNode>, second: Option<UiNode>) -> Option<UiNode> {
    match (first, second) {
        (Some(a), Some(b)) => Some(hrow(8, Justify::End, vec![a, b])),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

fn harness_update_trailing(version: Option<&AcpHarnessVersionStatus>) -> Option<UiNode> {
    let status = version?;
    (status.phase == AcpUpdatePhase::Updating).then(|| UiNode::Spinner {
        label: Some("Updating...".to_owned()),
        size: Some(14),
    })
}

fn harness_version_row(
    harness: &AcpHarnessProfile,
    version: Option<&AcpHarnessVersionStatus>,
    view: &ComputeView,
) -> Option<UiNode> {
    if harness.update.is_none() && version.is_none() {
        return None;
    }
    let summary = version_summary_text(version);
    let action = version_row_action(version);
    let mut lines = vec![
        bold("CLI version", TextSize::Xs, UiTone::Muted),
        text(summary, TextSize::Xs, version_summary_tone(version)),
    ];
    if let Some(msg) = version
        .filter(|v| v.phase != AcpUpdatePhase::Idle)
        .and_then(|v| v.message.as_deref())
    {
        lines.push(text(msg, TextSize::Xs, version_summary_tone(version)));
    }
    let mut children = vec![vcol(2, lines)];
    if let Some(item) = view
        .updates
        .iter()
        .find(|i| i.id == harness.id && i.remote_auto_update == Some(true))
    {
        children.extend(update_controls(item));
    } else if let Some(action) = action {
        children.push(action);
    }
    Some(hrow(12, Justify::Between, children))
}

fn version_summary_text(version: Option<&AcpHarnessVersionStatus>) -> String {
    let Some(st) = version else {
        return "Not checked yet".to_owned();
    };
    if !st.installed {
        return "Not installed".to_owned();
    }
    match (st.installed_version.as_deref(), st.latest_version.as_deref()) {
        (Some(inst), Some(lat)) if st.update_available => format!("v{inst} → v{lat} available"),
        (Some(inst), Some(_)) => format!("v{inst} · up to date"),
        (Some(inst), None) => format!("v{inst}"),
        (None, Some(lat)) => format!("Installed (latest v{lat})"),
        (None, None) => "Installed".to_owned(),
    }
}

fn version_summary_tone(version: Option<&AcpHarnessVersionStatus>) -> UiTone {
    let Some(st) = version else {
        return UiTone::Muted;
    };
    match st.phase {
        AcpUpdatePhase::Failed => UiTone::Danger,
        AcpUpdatePhase::Unchanged => UiTone::Warning,
        AcpUpdatePhase::Succeeded => UiTone::Success,
        AcpUpdatePhase::Updating => UiTone::Accent,
        AcpUpdatePhase::Idle => {
            if st.update_available {
                UiTone::Accent
            } else {
                UiTone::Default
            }
        }
    }
}

fn version_row_action(version: Option<&AcpHarnessVersionStatus>) -> Option<UiNode> {
    version
        .is_some_and(|v| v.phase == AcpUpdatePhase::Updating)
        .then(|| UiNode::Spinner {
            label: Some("Updating...".to_owned()),
            size: Some(14),
        })
}

fn harness_auth_row(harness: &AcpHarnessProfile, auth: &HarnessAuthView<'_>) -> UiNode {
    let auth_actions = match auth.control {
        HarnessAuthControl::SignedIn => vec![
            Btn::ui(format!("compute-recheck-{}", harness.id), "check_harness_auth")
                .label("Re-check")
                .icon("refresh-cw")
                .variant(ButtonVariant::Ghost)
                .payload(json!({ "harness_id": harness.id }))
                .build(),
            Btn::ui(format!("compute-logout-{}", harness.id), "logout_harness")
                .label("Sign out")
                .variant(ButtonVariant::Danger)
                .payload(json!({ "harness_id": harness.id }))
                .build(),
        ],
        HarnessAuthControl::SigningIn => vec![UiNode::Spinner {
            label: Some("Signing in...".to_owned()),
            size: Some(14),
        }],
        HarnessAuthControl::SignedOut { host_ready } => {
            vec![harness_sign_in_btn(harness, host_ready)]
        }
    };
    let mut left_lines = vec![
        bold("Account", TextSize::Xs, UiTone::Muted),
        text(auth.auth_text, TextSize::Xs, UiTone::Default),
    ];
    if let Some(note) = auth.checked_note {
        left_lines.push(text(note, TextSize::Xs, UiTone::Muted));
    }
    hrow(
        12,
        Justify::Between,
        vec![vcol(2, left_lines), hrow(8, Justify::End, auth_actions)],
    )
}

#[cfg(all(feature = "native", not(all(target_arch = "wasm32", target_os = "unknown"))))]
fn format_checked_time(checked_at_ms: u64) -> String {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let diff_secs = now_ms.saturating_sub(checked_at_ms) / 1000;
    if diff_secs < 10 {
        "Last checked just now".to_owned()
    } else if diff_secs < 60 {
        format!("Last checked {diff_secs}s ago")
    } else if diff_secs < 3600 {
        format!("Last checked {}m ago", diff_secs / 60)
    } else if diff_secs < 86_400 {
        format!("Last checked {}h ago", diff_secs / 3600)
    } else {
        format!("Last checked {}d ago", diff_secs / 86_400)
    }
}

#[cfg(any(not(feature = "native"), all(target_arch = "wasm32", target_os = "unknown")))]
fn format_checked_time(checked_at_ms: u64) -> String {
    let secs = (checked_at_ms / 1000) % 86_400;
    let hh = secs / 3600;
    let mm = (secs % 3600) / 60;
    format!("Last checked {hh:02}:{mm:02} UTC")
}

fn harness_host_row(acp: &ListAcpRemoteRes, harness: &AcpHarnessProfile) -> UiNode {
    let host_items: Vec<SegItem> = acp
        .hosts
        .iter()
        .map(|h| {
            SegItem::ui(
                format!("compute-host-{}-{}", harness.id, h.id),
                &h.label,
                h.id == acp.active_host_id,
                "select_host",
                json!({ "host_id": h.id }),
            )
        })
        .collect();
    hrow(
        12,
        Justify::Between,
        vec![
            bold("ACP runs on", TextSize::Xs, UiTone::Muted),
            segmented(host_items),
        ],
    )
}

fn harness_toggle_row(
    id: &str,
    label: &str,
    checked: bool,
    action_id: &str,
    payload: serde_json::Value,
) -> UiNode {
    hrow(
        12,
        Justify::Between,
        vec![
            text(label, TextSize::Xs, UiTone::Default),
            UiNode::ToggleSwitch {
                id: id.to_owned(),
                label: None,
                checked,
                service: UI_SERVICE.to_owned(),
                plugin_id: ID.to_owned(),
                action_id: action_id.to_owned(),
                payload,
            },
        ],
    )
}

struct AgentRowSpec<'a> {
    id: &'a str,
    icon: &'a str,
    label: &'a str,
    subtitle: &'a str,
    dot_tone: UiTone,
    expanded: bool,
    trailing: Option<UiNode>,
}

fn disclosure(id: &str, action: &str, header: UiNode, content: Option<UiNode>) -> UiNode {
    boxed(
        NodeStyle {
            key: Some(format!("agents-{action}-{id}")),
            action_preview: Some(Box::new(nacho_contracts::ui::ActionPreview::Disclosure {
                on: nacho_contracts::ui::ActionMatch {
                    service: UI_SERVICE.into(),
                    action_id: action.into(),
                },
                expanded: content.is_some(),
            })),
            ..Default::default()
        },
        std::iter::once(header).chain(content).collect(),
    )
}

fn agent_identity(spec: &AgentRowSpec<'_>) -> UiNode {
    UiNode::Clickable {
        id: format!("agents-row-{}", spec.id),
        style: NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            gap: Some(10),
            flex_grow: Some(1),
            padding_y: Some(2),
            ..NodeStyle::default()
        },
        active: false,
        service: UI_SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "toggle_expand_agent".to_owned(),
        payload: json!({ "id": spec.id }),
        children: vec![
            UiNode::StatusDot {
                tone: spec.dot_tone,
                size: Some(7),
            },
            icon_badge(spec.icon, true),
            boxed(
                NodeStyle {
                    axis: Axis::Vertical,
                    gap: Some(2),
                    flex_grow: Some(1),
                    ..NodeStyle::default()
                },
                vec![
                    bold_truncated(spec.label, TextSize::Sm, UiTone::Default),
                    text(spec.subtitle, TextSize::Xs, UiTone::Muted),
                ],
            ),
        ],
        context_menu: Vec::new(),
    }
}

fn agent_row_header(spec: AgentRowSpec<'_>) -> UiNode {
    let left_click = agent_identity(&spec);
    let chevron = if spec.expanded {
        "chevron-down"
    } else {
        "chevron-right"
    };
    let mut right = Vec::new();
    if let Some(btn) = spec.trailing {
        right.push(btn);
    }
    right.push(
        Btn::ui(format!("agents-expand-{}", spec.id), "toggle_expand_agent")
            .icon(chevron)
            .variant(ButtonVariant::Ghost)
            .payload(json!({ "id": spec.id }))
            .build(),
    );
    boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            gap: Some(12),
            padding_y: Some(8),
            border: Some(BorderSide::Bottom),
            ..NodeStyle::default()
        },
        vec![left_click, hrow(8, Justify::End, right)],
    )
}

fn inline_panel(children: Vec<UiNode>) -> UiNode {
    boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(12),
            padding_x: Some(16),
            padding_y: Some(14),
            bg: Some(SurfaceBg::Code),
            border: Some(BorderSide::Bottom),
            ..NodeStyle::default()
        },
        children,
    )
}

pub(crate) fn onboarding_rows(snapshot: ListAcpRemoteRes) -> Vec<UiNode> {
    let view = ComputeView {
        acp: Some(snapshot),
        ..Default::default()
    };
    let mut rows = Vec::new();
    for harness in view.acp.iter().flat_map(|acp| &acp.harnesses).filter(|h| h.enabled) {
        let signed_in = view.auth_for(&harness.id).is_some_and(|s| s.state == AcpAuthState::SignedIn);
        let control = if signed_in {
            text("Connected ✓", TextSize::Sm, UiTone::Success)
        } else {
            harness_sign_in_btn(harness, view.active_host_ready())
        };
        let identity = hrow(10, Justify::Start, vec![
            icon_badge(harness.icon.as_deref().unwrap_or("terminal"), signed_in),
            bold(&harness.label, TextSize::Base, UiTone::Default),
        ]);
        rows.push(hrow(12, Justify::Between, vec![identity, control]));
    }
    rows
}

fn update_controls(item: &nacho_contracts::managed_updates::ManagedUpdate) -> Vec<UiNode> {
    let mut nodes = Vec::new();
    let button = |action: &str, label: &str, tip: &str| {
        Btn::ui(format!("cli-{}-{action}", item.id), action)
            .label(label)
            .tooltip(tip)
            .payload(json!({"id":item.id}))
            .build()
    };
    if let Some(phase) = item.active_pause_phase.as_deref() {
        nodes.push(text(
            item.message.as_deref().unwrap_or(phase),
            TextSize::Xs,
            UiTone::Accent,
        ));
        if phase == "pausing" && item.can_force_pause == Some(true) {
            nodes.push(button(
                "force_pause_update",
                "Pause now",
                "Pause immediately",
            ));
        }
        if phase == "pausing" && item.can_cancel == Some(true) {
            nodes.push(button(
                "cancel_update",
                "Cancel",
                "Cancel and resume threads",
            ));
        }
    } else if item.can_apply && item.conflicting_turns.unwrap_or_default() > 0 {
        nodes.push(button(
            "apply_cli_update",
            "Pause & Update",
            "Pause affected threads at a step boundary, install and automatically resume",
        ));
    } else if item.can_apply {
        nodes.push(button("apply_cli_update", "Update", "Update CLI"));
    }
    nodes
}

#[test]
fn pause_controls_follow_phase() {
    let mut item = nacho_contracts::managed_updates::ManagedUpdate {
        id: "cli".into(),
        conflicting_turns: Some(1),
        can_apply: true,
        status: nacho_contracts::managed_updates::UpdateStatus::Available,
        ..Default::default()
    };
    let render = |item| json!(update_controls(&item)).to_string();
    assert!(render(item.clone()).contains("Pause & Update"));
    item.status = nacho_contracts::managed_updates::UpdateStatus::Updating;
    item.active_pause_phase = Some("pausing".into());
    item.can_force_pause = Some(true);
    item.can_cancel = Some(true);
    let ui = render(item.clone());
    for label in ["Pause now", "Cancel", "force_pause_update", "cancel_update"] {
        assert!(ui.contains(label));
    }
    item.active_pause_phase = Some("updating".into());
    assert!(!render(item).contains("cancel_update"));
}
