use nacho_contracts::acp_remote::{
    AcpActionButton, AcpAuthAttempt, AcpAuthChallengeKind, AcpAuthState, AcpConfigField,
    AcpHarnessProfile, AcpHostDescriptor,
};
use nacho_contracts::sandbox::{SandboxActionButton, SandboxConfigField, SandboxProviderView};
use nacho_contracts::ui::{
    Axis, BorderSide, ButtonVariant, Justify, NodeStyle, SurfaceBg, TextSize, UiActionTarget,
    UiNode, UiTone,
};
use serde_json::{Value, json};

use crate::manifest::{ID, UI_SERVICE};
use crate::model::{ComputeRow, ComputeView};
use crate::state::{ActiveSheet, ComputeUiState};
use crate::ui::primitives::{Btn, SegItem, bold, boxed, hrow, icon_badge, mono, segmented, text, vcol};

pub(crate) fn render_overlay(view: &ComputeView, ui_state: &ComputeUiState) -> UiNode {
    let Some(sheet) = &ui_state.active_sheet else {
        return UiNode::Spacer;
    };
    let content = match sheet {
        ActiveSheet::Provider { key } => match view.find_row(key) {
            Some(row) => provider_sheet(row, view),
            None => return UiNode::Spacer,
        },
        ActiveSheet::HarnessAuth {
            harness_id,
            attempt,
            error,
        } => {
            let Some(harness) = view
                .acp
                .as_ref()
                .and_then(|acp| acp.harnesses.iter().find(|h| h.id == *harness_id))
            else {
                return UiNode::Spacer;
            };
            harness_auth_sheet(view, harness, attempt.as_ref(), error.as_deref())
        }
    };
    UiNode::Overlay {
        id: "compute-active-sheet".to_owned(),
        dim_backdrop: true,
        dismiss: Some(UiActionTarget {
            service: UI_SERVICE.to_owned(),
            plugin_id: ID.to_owned(),
            action_id: "close_sheet".to_owned(),
            payload: Value::Null,
        }),
        children: vec![sheet_frame(content)],
    }
}

fn sheet_frame(inner: Vec<UiNode>) -> UiNode {
    boxed(
        NodeStyle {
            axis: Axis::Vertical,
            width: Some(480),
            max_width: Some(520),
            padding_x: Some(20),
            padding_y: Some(18),
            gap: Some(14),
            bg: Some(SurfaceBg::Panel),
            border: Some(BorderSide::All),
            radius: Some(12),
            ..NodeStyle::default()
        },
        inner,
    )
}

fn sheet_header(icon: &str, title: &str, subtitle: &str) -> UiNode {
    let left = hrow(
        10,
        Justify::Start,
        vec![
            icon_badge(icon),
            vcol(
                2,
                vec![
                    bold(title, TextSize::Base, UiTone::Default),
                    text(subtitle, TextSize::Xs, UiTone::Muted),
                ],
            ),
        ],
    );
    let close = Btn::ui("compute-sheet-close", "close_sheet")
        .icon("x")
        .variant(ButtonVariant::Ghost)
        .build();
    hrow(10, Justify::Between, vec![left, close])
}

fn provider_sheet(row: &ComputeRow, view: &ComputeView) -> Vec<UiNode> {
    let subtitle = if row.connected {
        row.sandbox
            .as_ref()
            .and_then(|s| s.provider.status_detail.clone())
            .or_else(|| row.acp_host.as_ref().and_then(|h| h.status_detail.clone()))
            .unwrap_or_else(|| "Connected".to_owned())
    } else {
        "Needs setup".to_owned()
    };
    let mut children = vec![sheet_header(&row.icon, &row.label, &subtitle), UiNode::Divider];
    if let Some(sb) = &row.sandbox {
        children.extend(sandbox_sheet_body(sb));
    } else if let Some(host) = &row.acp_host {
        children.extend(standalone_host_fields(host));
    }
    let advanced = provider_advanced_nodes(row, view);
    if !advanced.is_empty() {
        children.push(UiNode::Collapsible {
            id: format!("compute-adv-{}", row.key),
            title: "Advanced".to_owned(),
            subtitle: None,
            trailing: None,
            icon: Some("sliders".to_owned()),
            tone: UiTone::Muted,
            default_open: false,
            live: false,
            children: advanced,
        });
    }
    children.push(sheet_footer_hint("esc to close"));
    children
}

fn sandbox_sheet_body(sb: &SandboxProviderView) -> Vec<UiNode> {
    let mut nodes = Vec::new();
    for field in &sb.provider.config_fields {
        nodes.push(sandbox_field_row(sb, field));
    }
    let grouped = sandbox_grouped_actions(sb);
    if !grouped.is_empty() {
        nodes.push(hrow(
            8,
            Justify::Between,
            vec![text("Machine size", TextSize::Xs, UiTone::Muted), segmented(grouped)],
        ));
    }
    let primary_actions: Vec<UiNode> = sb
        .provider
        .actions
        .iter()
        .filter(|act| act.group.is_none() && act.action != "disconnect")
        .map(|act| sandbox_action_btn(sb, act))
        .collect();
    if !primary_actions.is_empty() {
        nodes.push(UiNode::Row {
            gap: 8,
            children: primary_actions,
        });
    }
    nodes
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
            action_id: act.action.clone(),
            payload: act.payload.clone().unwrap_or(Value::Null),
            service: sb.provider.service.clone(),
            plugin_id: sb.provider.plugin_id.clone(),
        })
        .collect()
}

fn sandbox_field_row(sb: &SandboxProviderView, field: &SandboxConfigField) -> UiNode {
    let field_id = format!("compute-sb-field-{}-{}", sb.provider.id, field.key);
    let input = UiNode::TextInput {
        field_id: field_id.clone(),
        placeholder: field.placeholder.clone(),
        value: field.current_value.clone().unwrap_or_default(),
        icon: Some(if field.secret { "key" } else { "sliders" }.to_owned()),
        shortcut_hint: None,
        masked: field.secret,
        service: sb.provider.service.clone(),
        plugin_id: sb.provider.plugin_id.clone(),
        submit_action: Some(field.action.clone()),
    };
    let save = Btn::ui(
        format!("compute-sb-save-{}-{}", sb.provider.id, field.key),
        &field.action,
    )
    .target(&sb.provider.service, &sb.provider.plugin_id)
    .label("Save")
    .variant(ButtonVariant::Primary)
    .payload(json!({ "field": field.key }))
    .fields(vec![field_id])
    .build();
    vcol(
        6,
        vec![
            text(&field.label, TextSize::Xs, UiTone::Muted),
            UiNode::Row {
                gap: 8,
                children: vec![input, save],
            },
        ],
    )
}

fn sandbox_action_btn(sb: &SandboxProviderView, act: &SandboxActionButton) -> UiNode {
    let mut btn = Btn::ui(
        format!("compute-sb-act-{}-{}", sb.provider.id, act.id),
        &act.action,
    )
    .target(&sb.provider.service, &sb.provider.plugin_id)
    .label(&act.label)
    .variant(if act.action == "disconnect" {
        ButtonVariant::Danger
    } else {
        ButtonVariant::Secondary
    })
    .payload(act.payload.clone().unwrap_or(Value::Null));
    if let Some(icon) = act.icon.as_deref() {
        btn = btn.icon(icon);
    }
    btn.build()
}

fn standalone_host_fields(host: &AcpHostDescriptor) -> Vec<UiNode> {
    host.config_fields
        .iter()
        .map(|f| host_field_row(host, f))
        .collect()
}

fn provider_advanced_nodes(row: &ComputeRow, view: &ComputeView) -> Vec<UiNode> {
    let mut nodes = Vec::new();
    if let Some(sb) = &row.sandbox {
        if let Some(spec) = &sb.provider.instance_spec {
            nodes.push(UiNode::KeyValue {
                key: "Active spec".to_owned(),
                value: spec.clone(),
            });
        }
        for act in sb.provider.actions.iter().filter(|a| a.action == "disconnect") {
            nodes.push(sandbox_action_btn(sb, act));
        }
    }
    if row.sandbox.is_some()
        && let Some(host) = &row.acp_host
    {
        for field in &host.config_fields {
            nodes.push(host_field_row(host, field));
        }
        for act in &host.actions {
            nodes.push(host_action_btn(host, act));
        }
    }
    if row.acp_host.is_some()
        && let Some(acp) = &view.acp
    {
        nodes.push(mcp_callback_row(acp.mcp_public_base_url.as_deref()));
    }
    nodes
}

fn host_field_row(host: &AcpHostDescriptor, field: &AcpConfigField) -> UiNode {
    let field_id = format!("compute-host-field-{}-{}", host.id, field.key);
    let input = UiNode::TextInput {
        field_id: field_id.clone(),
        placeholder: field.placeholder.clone(),
        value: field.current_value.clone().unwrap_or_default(),
        icon: Some(if field.secret { "key" } else { "link" }.to_owned()),
        shortcut_hint: None,
        masked: field.secret,
        service: host.service.clone(),
        plugin_id: host.plugin_id.clone(),
        submit_action: Some(field.action.clone()),
    };
    let save = Btn::ui(
        format!("compute-host-save-{}-{}", host.id, field.key),
        &field.action,
    )
    .target(&host.service, &host.plugin_id)
    .label("Save")
    .payload(json!({ "field": field.key }))
    .fields(vec![field_id])
    .build();
    vcol(
        6,
        vec![
            text(&field.label, TextSize::Xs, UiTone::Muted),
            UiNode::Row {
                gap: 8,
                children: vec![input, save],
            },
        ],
    )
}

fn host_action_btn(host: &AcpHostDescriptor, act: &AcpActionButton) -> UiNode {
    let mut btn = Btn::ui(
        format!("compute-host-act-{}-{}", host.id, act.id),
        &act.action,
    )
    .target(&host.service, &host.plugin_id)
    .label(&act.label)
    .payload(act.payload.clone().unwrap_or(Value::Null));
    if let Some(icon) = act.icon.as_deref() {
        btn = btn.icon(icon);
    }
    btn.build()
}

fn mcp_callback_row(current: Option<&str>) -> UiNode {
    let field_id = "compute-mcp-base".to_owned();
    let input = UiNode::TextInput {
        field_id: field_id.clone(),
        placeholder: "Auto-synced from cloud runtime or enter URL".to_owned(),
        value: current.unwrap_or_default().to_owned(),
        icon: Some("link".to_owned()),
        shortcut_hint: None,
        masked: false,
        service: UI_SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        submit_action: Some("set_mcp_base_url".to_owned()),
    };
    let save = Btn::ui("compute-save-mcp", "set_mcp_base_url")
        .label("Save")
        .fields(vec![field_id])
        .build();
    vcol(
        6,
        vec![
            text("MCP Callback URL", TextSize::Xs, UiTone::Muted),
            UiNode::Row {
                gap: 8,
                children: vec![input, save],
            },
        ],
    )
}

fn harness_auth_sheet(
    view: &ComputeView,
    harness: &AcpHarnessProfile,
    attempt: Option<&AcpAuthAttempt>,
    error: Option<&str>,
) -> Vec<UiNode> {
    let host_label = active_host_label(view);
    let subtitle = format!("Runs on {host_label}");
    let mut children = vec![
        sheet_header("terminal", &format!("Sign in to {}", harness.label), &subtitle),
        UiNode::Divider,
    ];
    if let Some(err) = error {
        children.push(text(err, TextSize::Xs, UiTone::Danger));
    }
    let existing = view.auth_for(&harness.id);
    if existing.is_some_and(|st| st.state == AcpAuthState::SignedIn) && attempt.is_none() {
        children.extend(signed_in_body(harness, existing));
    } else if let Some(spec) = &harness.auth {
        children.extend(challenge_body(harness, spec.challenge_kind, attempt));
    } else {
        children.push(text(
            "Sign-in for this harness is managed directly on the compute host.",
            TextSize::Sm,
            UiTone::Muted,
        ));
    }
    children.push(sheet_footer_hint("esc to close"));
    children
}

fn signed_in_body(
    harness: &AcpHarnessProfile,
    status: Option<&nacho_contracts::acp_remote::AcpAuthStatus>,
) -> Vec<UiNode> {
    let who = status
        .and_then(|s| s.identity.clone().or_else(|| s.detail.clone()))
        .unwrap_or_else(|| "Authenticated on active host".to_owned());
    let recheck = Btn::ui(format!("compute-recheck-{}", harness.id), "check_harness_auth")
        .label("Re-check")
        .icon("refresh-cw")
        .payload(json!({ "harness_id": harness.id }))
        .build();
    let sign_out = Btn::ui(format!("compute-logout-{}", harness.id), "logout_harness")
        .label("Sign out")
        .icon("log-out")
        .variant(ButtonVariant::Danger)
        .payload(json!({ "harness_id": harness.id }))
        .build();
    vec![
        UiNode::KeyValue {
            key: "Status".to_owned(),
            value: who,
        },
        UiNode::Row {
            gap: 8,
            children: vec![recheck, sign_out],
        },
    ]
}

fn challenge_body(
    harness: &AcpHarnessProfile,
    kind: AcpAuthChallengeKind,
    attempt: Option<&AcpAuthAttempt>,
) -> Vec<UiNode> {
    let hint = harness
        .auth
        .as_ref()
        .and_then(|s| s.prompt_hint.as_deref())
        .unwrap_or("Complete sign-in in your browser.");
    match kind {
        AcpAuthChallengeKind::Secret => secret_challenge_body(harness, hint),
        AcpAuthChallengeKind::PasteCodeBack => paste_code_challenge_body(harness, hint, attempt),
        AcpAuthChallengeKind::EnterCodeOnSite => device_code_challenge_body(harness, hint, attempt),
        AcpAuthChallengeKind::AwaitApproval => approval_challenge_body(harness, hint, attempt),
    }
}

fn secret_challenge_body(harness: &AcpHarnessProfile, hint: &str) -> Vec<UiNode> {
    let env_label = harness
        .auth
        .as_ref()
        .and_then(|s| s.api_key_env.as_deref())
        .unwrap_or("API_KEY");
    let field_id = format!("compute-secret-{}", harness.id);
    let input = UiNode::TextInput {
        field_id: field_id.clone(),
        placeholder: env_label.to_owned(),
        value: String::new(),
        icon: Some("key".to_owned()),
        shortcut_hint: None,
        masked: true,
        service: UI_SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        submit_action: Some("submit_harness_key".to_owned()),
    };
    let save = Btn::ui(format!("compute-save-key-{}", harness.id), "submit_harness_key")
        .label("Sign in")
        .variant(ButtonVariant::Primary)
        .payload(json!({ "harness_id": harness.id }))
        .fields(vec![field_id])
        .build();
    vec![
        text(hint, TextSize::Sm, UiTone::Muted),
        vcol(
            6,
            vec![
                mono(env_label, TextSize::Xs, UiTone::Muted),
                UiNode::Row {
                    gap: 8,
                    children: vec![input, save],
                },
            ],
        ),
    ]
}

fn paste_code_challenge_body(
    harness: &AcpHarnessProfile,
    hint: &str,
    attempt: Option<&AcpAuthAttempt>,
) -> Vec<UiNode> {
    let mut nodes = vec![text(hint, TextSize::Sm, UiTone::Muted)];
    let Some(att) = attempt else {
        nodes.push(UiNode::Spinner {
            label: Some("Starting CLI sign-in on host...".to_owned()),
            size: Some(16),
        });
        return nodes;
    };
    if let Some(url) = &att.verification_url {
        nodes.push(open_link_block(url));
    } else {
        nodes.push(UiNode::Spinner {
            label: Some(
                att.detail
                    .clone()
                    .unwrap_or_else(|| "Waiting for sign-in link...".to_owned()),
            ),
            size: Some(16),
        });
        nodes.push(poll_button(&att.attempt_id, "Refresh link"));
    }
    let field_id = format!("compute-code-{}", harness.id);
    let input = UiNode::TextInput {
        field_id: field_id.clone(),
        placeholder: "Paste authorization code from browser".to_owned(),
        value: String::new(),
        icon: Some("key".to_owned()),
        shortcut_hint: None,
        masked: false,
        service: UI_SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        submit_action: Some("submit_harness_code".to_owned()),
    };
    let submit = Btn::ui("compute-submit-code", "submit_harness_code")
        .label("Verify & Sign in")
        .variant(ButtonVariant::Primary)
        .payload(json!({
            "harness_id": harness.id,
            "attempt_id": att.attempt_id,
        }))
        .fields(vec![field_id])
        .build();
    nodes.push(vcol(
        6,
        vec![
            text("Authorization code", TextSize::Xs, UiTone::Muted),
            UiNode::Row {
                gap: 8,
                children: vec![input, submit],
            },
        ],
    ));
    nodes
}

fn device_code_challenge_body(
    _harness: &AcpHarnessProfile,
    hint: &str,
    attempt: Option<&AcpAuthAttempt>,
) -> Vec<UiNode> {
    let mut nodes = vec![text(hint, TextSize::Sm, UiTone::Muted)];
    let Some(att) = attempt else {
        nodes.push(UiNode::Spinner {
            label: Some("Requesting device code from host...".to_owned()),
            size: Some(16),
        });
        return nodes;
    };
    if let Some(code) = &att.user_code {
        nodes.push(UiNode::Code {
            value: code.clone(),
            language: Some("text".to_owned()),
        });
    }
    if let Some(url) = &att.verification_url {
        nodes.push(open_link_block(url));
    }
    nodes.push(hrow(
        10,
        Justify::Between,
        vec![
            UiNode::Spinner {
                label: Some(
                    att.detail
                        .clone()
                        .unwrap_or_else(|| "Waiting for browser approval...".to_owned()),
                ),
                size: Some(16),
            },
            poll_button(&att.attempt_id, "Check status"),
        ],
    ));
    nodes
}

fn approval_challenge_body(
    _harness: &AcpHarnessProfile,
    hint: &str,
    attempt: Option<&AcpAuthAttempt>,
) -> Vec<UiNode> {
    let mut nodes = vec![text(hint, TextSize::Sm, UiTone::Muted)];
    let Some(att) = attempt else {
        nodes.push(UiNode::Spinner {
            label: Some("Starting sign-in on host...".to_owned()),
            size: Some(16),
        });
        return nodes;
    };
    if let Some(url) = &att.verification_url {
        nodes.push(open_link_block(url));
    }
    nodes.push(hrow(
        10,
        Justify::Between,
        vec![
            UiNode::Spinner {
                label: Some("Waiting for browser approval...".to_owned()),
                size: Some(16),
            },
            poll_button(&att.attempt_id, "Check status"),
        ],
    ));
    nodes
}

fn open_link_block(url: &str) -> UiNode {
    let open = Btn::ui("compute-open-auth-url", "open_auth_url")
        .label("Open sign-in link")
        .icon("external-link")
        .variant(ButtonVariant::Secondary)
        .payload(json!({ "url": url }))
        .build();
    vcol(
        6,
        vec![
            open,
            UiNode::SelectableText {
                id: "compute-auth-url-text".to_owned(),
                value: url.to_owned(),
                size: TextSize::Xs,
                tone: UiTone::Muted,
            },
        ],
    )
}

fn poll_button(attempt_id: &str, label: &str) -> UiNode {
    Btn::ui("compute-poll-auth", "poll_harness_auth")
        .label(label)
        .icon("refresh-cw")
        .variant(ButtonVariant::Secondary)
        .payload(json!({ "attempt_id": attempt_id }))
        .build()
}

fn active_host_label(view: &ComputeView) -> String {
    let Some(acp) = &view.acp else {
        return "compute host".to_owned();
    };
    acp.hosts
        .iter()
        .find(|h| h.id == acp.active_host_id)
        .map_or_else(|| acp.active_host_id.clone(), |h| h.label.clone())
}

fn sheet_footer_hint(hint: &str) -> UiNode {
    hrow(
        8,
        Justify::End,
        vec![mono(hint, TextSize::Xs, UiTone::Muted)],
    )
}
