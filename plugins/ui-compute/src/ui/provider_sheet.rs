use nacho_contracts::acp_remote::{AcpActionButton, AcpConfigField, AcpHostDescriptor};
use nacho_contracts::sandbox::{
    SandboxActionButton, SandboxCliAuthState, SandboxConfigField, SandboxConnectProbeRes,
    SandboxProviderView,
};
use nacho_contracts::ui::{
    Axis, BorderSide, ButtonVariant, Justify, NodeStyle, SurfaceBg, TextSize, UiNode, UiTone,
};
use serde_json::{Value, json};

use crate::manifest::{ID, UI_SERVICE};
use crate::model::{ComputeRow, ComputeView};
use crate::state::SheetFeedback;
use crate::ui::primitives::{
    Btn, SegItem, bold, boxed, feedback_box, hrow, input_with_action, segmented, text, vcol,
};
use crate::ui::runtime_sheet;
use crate::ui::sheets::sheet_header;

pub(crate) struct ProviderSheetState<'a> {
    pub probe: Option<&'a SandboxConnectProbeRes>,
    pub feedback: Option<&'a SheetFeedback>,
    pub saved: Option<&'a str>,
    pub confirming_disconnect: bool,
}

pub(crate) fn render(
    row: &ComputeRow,
    view: &ComputeView,
    state: ProviderSheetState<'_>,
) -> Vec<UiNode> {
    let subtitle = provider_subtitle(row);
    let mut children = vec![
        sheet_header(&row.icon, &row.label, &subtitle, row.connected),
        UiNode::Divider,
    ];
    if let Some(fb) = state.feedback {
        children.push(feedback_box(&fb.message, fb.is_error));
    }
    if let Some(rt) = &row.runtime {
        children.extend(runtime_sheet::render_runtime_body(rt));
    }
    if let Some(sb) = &row.sandbox {
        if row.connected {
            children.extend(connected_sandbox_body(sb));
        } else {
            children.extend(disconnected_sandbox_body(sb, state.probe, state.saved));
        }
    } else if let Some(host) = &row.acp_host {
        children.extend(standalone_host_fields(host, state.saved));
    }
    let advanced = provider_advanced_nodes(row, view, state.saved, state.confirming_disconnect);
    if !advanced.is_empty() {
        children.push(UiNode::Collapsible {
            id: format!("compute-adv-{}", row.key),
            title: "Advanced".to_owned(),
            subtitle: None,
            trailing: None,
            icon: None,
            tone: UiTone::Muted,
            default_open: state.confirming_disconnect,
            live: false,
            children: advanced,
        });
    }
    children
}

fn provider_subtitle(row: &ComputeRow) -> String {
    if row.acp_host.is_some() && row.sandbox.is_none() && row.runtime.is_none() {
        return row.subtitle.clone();
    }
    if row.connected {
        row.runtime
            .as_ref()
            .and_then(|r| r.status_detail.clone())
            .or_else(|| {
                row.sandbox
                    .as_ref()
                    .and_then(|s| s.provider.status_detail.clone())
            })
            .or_else(|| row.acp_host.as_ref().and_then(|h| h.status_detail.clone()))
            .unwrap_or_else(|| "Connected".to_owned())
    } else {
        "Not connected".to_owned()
    }
}

fn connected_sandbox_body(sb: &SandboxProviderView) -> Vec<UiNode> {
    let mut nodes = Vec::new();
    let grouped = sandbox_grouped_actions(sb);
    if !grouped.is_empty() {
        nodes.push(vcol(
            8,
            vec![
                text("Machine size", TextSize::Xs, UiTone::Muted),
                segmented(grouped),
            ],
        ));
    }
    nodes
}

fn disconnected_sandbox_body(
    sb: &SandboxProviderView,
    probe: Option<&SandboxConnectProbeRes>,
    saved: Option<&str>,
) -> Vec<UiNode> {
    let mut nodes = Vec::new();
    let has_probe_card = probe.is_some_and(|p| p.cli_state != SandboxCliAuthState::Unavailable);
    if let Some(p) = probe.filter(|p| p.cli_state != SandboxCliAuthState::Unavailable) {
        nodes.push(connect_probe_card(sb, p));
        if !sb.provider.config_fields.is_empty() {
            nodes.push(or_divider("Or enter an API key"));
        }
    }
    for field in &sb.provider.config_fields {
        nodes.push(sandbox_field_row(sb, field, saved));
    }
    if !has_probe_card {
        for act in sb
            .provider
            .actions
            .iter()
            .filter(|a| a.group.is_none() && a.action != "disconnect")
        {
            nodes.push(sandbox_action_btn(sb, act, ButtonVariant::Secondary));
        }
    }
    nodes
}

fn connect_probe_card(sb: &SandboxProviderView, probe: &SandboxConnectProbeRes) -> UiNode {
    let cli = probe.cli_label.as_deref().unwrap_or("CLI");
    match probe.cli_state {
        SandboxCliAuthState::Authenticated => probe_authenticated_card(sb, probe, cli),
        SandboxCliAuthState::NotAuthenticated => probe_login_card(sb, probe, cli),
        SandboxCliAuthState::NotInstalled => probe_install_card(probe, cli),
        SandboxCliAuthState::Unavailable => UiNode::Spacer,
    }
}

fn probe_authenticated_card(
    sb: &SandboxProviderView,
    probe: &SandboxConnectProbeRes,
    cli: &str,
) -> UiNode {
    let detail = probe
        .detail
        .as_deref()
        .unwrap_or("An authenticated CLI session was detected on this machine.");
    let action_id = probe
        .use_cli_action
        .as_deref()
        .unwrap_or("detect_cli_token");
    let label = probe
        .use_cli_label
        .as_deref()
        .unwrap_or("Use authenticated CLI");
    let btn = provider_proxy_btn(ProxyBtn {
        id: format!("compute-use-cli-{}", sb.provider.id),
        label,
        icon: Some("terminal"),
        variant: ButtonVariant::Primary,
        service: &sb.provider.service,
        plugin_id: &sb.provider.plugin_id,
        action_id,
        payload: Value::Null,
    });
    option_card(&format!("Use authenticated {cli}"), detail, vec![btn])
}

fn probe_login_card(sb: &SandboxProviderView, probe: &SandboxConnectProbeRes, cli: &str) -> UiNode {
    let detail = probe
        .detail
        .as_deref()
        .unwrap_or("The CLI is installed, but not signed in yet.");
    let auth_action = probe.cli_auth_action.as_deref().unwrap_or("run_cli_auth");
    let auth_label = probe
        .cli_auth_label
        .as_deref()
        .unwrap_or("Sign in with CLI");
    let run_btn = provider_proxy_btn(ProxyBtn {
        id: format!("compute-cli-login-{}", sb.provider.id),
        label: auth_label,
        icon: Some("log-in"),
        variant: ButtonVariant::Primary,
        service: &sb.provider.service,
        plugin_id: &sb.provider.plugin_id,
        action_id: auth_action,
        payload: Value::Null,
    });
    let recheck = Btn::ui("compute-recheck-cli", "recheck_provider_connect")
        .label("Re-check")
        .icon("refresh-cw")
        .variant(ButtonVariant::Ghost)
        .build();
    option_card(
        &format!("{cli} not signed in"),
        detail,
        vec![run_btn, recheck],
    )
}

fn probe_install_card(probe: &SandboxConnectProbeRes, cli: &str) -> UiNode {
    let detail = probe
        .detail
        .as_deref()
        .unwrap_or("CLI not detected. Install it first, then come back and click Re-check.");
    let mut actions = Vec::new();
    if let Some(url) = &probe.install_url {
        let lbl = probe.install_label.as_deref().unwrap_or("Install CLI");
        actions.push(
            Btn::ui("compute-install-cli", "open_auth_url")
                .label(lbl)
                .icon("external-link")
                .variant(ButtonVariant::Primary)
                .payload(json!({ "url": url }))
                .build(),
        );
    }
    actions.push(
        Btn::ui("compute-recheck-cli", "recheck_provider_connect")
            .label("Re-check")
            .icon("refresh-cw")
            .variant(ButtonVariant::Secondary)
            .build(),
    );
    option_card(&format!("{cli} not detected"), detail, actions)
}

fn option_card(title: &str, detail: &str, actions: Vec<UiNode>) -> UiNode {
    boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(10),
            padding_x: Some(14),
            padding_y: Some(12),
            bg: Some(SurfaceBg::Card),
            border: Some(BorderSide::All),
            radius: Some(10),
            ..NodeStyle::default()
        },
        vec![
            vcol(
                3,
                vec![
                    bold(title, TextSize::Sm, UiTone::Default),
                    text(detail, TextSize::Xs, UiTone::Muted),
                ],
            ),
            hrow(8, Justify::Start, actions),
        ],
    )
}

fn or_divider(label: &str) -> UiNode {
    hrow(
        10,
        Justify::Center,
        vec![
            boxed(
                NodeStyle {
                    flex_grow: Some(1),
                    ..NodeStyle::default()
                },
                vec![UiNode::Divider],
            ),
            text(label, TextSize::Xs, UiTone::Muted),
            boxed(
                NodeStyle {
                    flex_grow: Some(1),
                    ..NodeStyle::default()
                },
                vec![UiNode::Divider],
            ),
        ],
    )
}

fn sandbox_grouped_actions(sb: &SandboxProviderView) -> Vec<SegItem> {
    sb.provider
        .actions
        .iter()
        .filter(|act| act.group.is_some())
        .map(|act| SegItem {
            id: format!("compute-sb-seg-{}-{}", sb.provider.id, act.id),
            label: act.label.clone(),
            active: act.selected,
            action_id: "run_provider_action".to_owned(),
            payload: json!({
                "service": sb.provider.service,
                "plugin_id": sb.provider.plugin_id,
                "action_id": act.action,
                "payload": act.payload.clone().unwrap_or(Value::Null),
            }),
            service: UI_SERVICE.to_owned(),
            plugin_id: ID.to_owned(),
        })
        .collect()
}

fn sandbox_field_row(
    sb: &SandboxProviderView,
    field: &SandboxConfigField,
    saved: Option<&str>,
) -> UiNode {
    let field_id = format!("compute-sb-field-{}-{}", sb.provider.id, field.key);
    let confirmed = saved == Some(&field_id);
    let input = UiNode::TextInput {
        field_id: field_id.clone(),
        placeholder: field.placeholder.clone(),
        value: if field.secret {
            String::new()
        } else {
            field.current_value.clone().unwrap_or_default()
        },
        icon: Some(
            if field.secret {
                "key"
            } else {
                "sliders-horizontal"
            }
            .to_owned(),
        ),
        shortcut_hint: None,
        masked: field.secret,
        service: UI_SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        submit_action: Some("submit_provider_field".to_owned()),
    };
    let save = Btn::ui(
        format!("compute-sb-save-{}-{}", sb.provider.id, field.key),
        "run_provider_action",
    )
    .label(format!("Save {}", field.label))
    .variant(ButtonVariant::Secondary)
    .payload(json!({
        "service": sb.provider.service,
        "plugin_id": sb.provider.plugin_id,
        "action_id": field.action,
        "payload": { "field": field.key },
    }))
    .fields(vec![field_id])
    .build();
    config_field(&field.label, confirmed, input, save)
}

fn sandbox_action_btn(
    sb: &SandboxProviderView,
    act: &SandboxActionButton,
    variant: ButtonVariant,
) -> UiNode {
    provider_proxy_btn(ProxyBtn {
        id: format!("compute-sb-act-{}-{}", sb.provider.id, act.id),
        label: &act.label,
        icon: act.icon.as_deref(),
        variant,
        service: &sb.provider.service,
        plugin_id: &sb.provider.plugin_id,
        action_id: &act.action,
        payload: act.payload.clone().unwrap_or(Value::Null),
    })
}

struct ProxyBtn<'a> {
    id: String,
    label: &'a str,
    icon: Option<&'a str>,
    variant: ButtonVariant,
    service: &'a str,
    plugin_id: &'a str,
    action_id: &'a str,
    payload: Value,
}

fn provider_proxy_btn(spec: ProxyBtn<'_>) -> UiNode {
    let mut btn = Btn::ui(spec.id, "run_provider_action")
        .label(spec.label)
        .variant(spec.variant)
        .payload(json!({
            "service": spec.service,
            "plugin_id": spec.plugin_id,
            "action_id": spec.action_id,
            "payload": spec.payload,
        }));
    if let Some(ic) = spec.icon {
        btn = btn.icon(ic);
    }
    btn.build()
}

fn config_field(label: &str, confirmed: bool, input: UiNode, save: UiNode) -> UiNode {
    let caption = if confirmed {
        text(format!("{label} · Saved"), TextSize::Xs, UiTone::Success)
    } else {
        text(label, TextSize::Xs, UiTone::Muted)
    };
    vcol(6, vec![caption, input_with_action(input, save)])
}

fn standalone_host_fields(host: &AcpHostDescriptor, saved: Option<&str>) -> Vec<UiNode> {
    host.config_fields
        .iter()
        .map(|f| host_field_row(host, f, saved))
        .collect()
}

fn provider_advanced_nodes(
    row: &ComputeRow,
    view: &ComputeView,
    saved: Option<&str>,
    confirming_disconnect: bool,
) -> Vec<UiNode> {
    let mut nodes = Vec::new();
    if let Some(sb) = &row.sandbox {
        if row.connected {
            for field in &sb.provider.config_fields {
                nodes.push(sandbox_field_row(sb, field, saved));
            }
        }
        if let Some(spec) = &sb.provider.instance_spec {
            nodes.push(UiNode::KeyValue {
                key: "Active spec".to_owned(),
                value: spec.clone(),
            });
        }
        for act in sb
            .provider
            .actions
            .iter()
            .filter(|a| a.action == "disconnect")
        {
            nodes.push(sandbox_action_btn(sb, act, ButtonVariant::Danger));
        }
    }
    if let Some(rt) = &row.runtime
        && let Some(btn) = runtime_sheet::disconnect_button(rt, confirming_disconnect)
    {
        nodes.push(btn);
    }
    if row.sandbox.is_some()
        && row.connected
        && let Some(host) = &row.acp_host
    {
        for field in &host.config_fields {
            nodes.push(host_field_row(host, field, saved));
        }
        for act in &host.actions {
            nodes.push(host_action_btn(host, act));
        }
    }
    if row.acp_host.is_some()
        && (row.connected || row.sandbox.is_none())
        && let Some(acp) = &view.acp
    {
        nodes.push(mcp_callback_row(acp.mcp_public_base_url.as_deref(), saved));
    }
    nodes
}

fn host_field_row(host: &AcpHostDescriptor, field: &AcpConfigField, saved: Option<&str>) -> UiNode {
    let field_id = format!("compute-host-field-{}-{}", host.id, field.key);
    let is_url = field.key.ends_with("url");
    let confirmed = saved == Some(&field_id);
    let input = UiNode::TextInput {
        field_id: field_id.clone(),
        placeholder: if is_url {
            "https://proxy.example.com".to_owned()
        } else {
            field.placeholder.clone()
        },
        value: if field.secret {
            String::new()
        } else {
            field
                .current_value
                .clone()
                .filter(|v| !is_url || !v.contains(['@', '?', '#']))
                .unwrap_or_default()
        },
        icon: Some(if field.secret { "key" } else { "link" }.to_owned()),
        shortcut_hint: None,
        masked: field.secret,
        service: UI_SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        submit_action: Some("submit_provider_field".to_owned()),
    };
    let save = Btn::ui(
        format!("compute-host-save-{}-{}", host.id, field.key),
        "run_provider_action",
    )
    .label(format!("Save {}", field.label))
    .variant(ButtonVariant::Secondary)
    .payload(json!({
        "service": host.service,
        "plugin_id": host.plugin_id,
        "action_id": field.action,
        "payload": { "field": field.key },
    }))
    .fields(vec![field_id])
    .build();
    config_field(&field.label, confirmed, input, save)
}

fn host_action_btn(host: &AcpHostDescriptor, act: &AcpActionButton) -> UiNode {
    provider_proxy_btn(ProxyBtn {
        id: format!("compute-host-act-{}-{}", host.id, act.id),
        label: &act.label,
        icon: act.icon.as_deref(),
        variant: ButtonVariant::Secondary,
        service: &host.service,
        plugin_id: &host.plugin_id,
        action_id: &act.action,
        payload: act.payload.clone().unwrap_or(Value::Null),
    })
}

fn mcp_callback_row(current: Option<&str>, saved: Option<&str>) -> UiNode {
    let field_id = "compute-mcp-base".to_owned();
    let input = UiNode::TextInput {
        field_id: field_id.clone(),
        placeholder: "https://callback.example.com".to_owned(),
        value: current
            .filter(|v| !v.contains(['@', '?', '#']))
            .unwrap_or_default()
            .to_owned(),
        icon: Some("link".to_owned()),
        shortcut_hint: None,
        masked: false,
        service: UI_SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        submit_action: Some("set_mcp_base_url".to_owned()),
    };
    let save = Btn::ui("compute-save-mcp", "set_mcp_base_url")
        .label("Save callback URL")
        .variant(ButtonVariant::Secondary)
        .fields(vec![field_id])
        .build();
    config_field(
        "MCP Callback URL",
        saved == Some("compute-mcp-base"),
        input,
        save,
    )
}
