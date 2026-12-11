use nacho_contracts::acp_remote::{
    AcpAuthAttempt, AcpAuthChallengeKind, AcpHarnessProfile, AcpIntegrationFormField,
    AcpIntegrationInfo, AcpIntegrationMethod, AcpIntegrationMethodKind,
};
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, Justify, NodeStyle, SurfaceBg, TextSize, UiNode, UiTone,
};
use serde_json::json;

use crate::manifest::{ID, UI_SERVICE};
use crate::model::ComputeView;
use crate::ui::primitives::{Btn, bold, boxed, hrow, input_with_action, text, vcol};
use crate::ui::sheets::{
    active_host_label, auth_error_box, loopback_fallback_paste, open_link_block, poll_button,
    sheet_header,
};

pub(crate) fn render(
    view: &ComputeView,
    harness: &AcpHarnessProfile,
    integration: &AcpIntegrationInfo,
    attempt: Option<&AcpAuthAttempt>,
    error: Option<&str>,
) -> Vec<UiNode> {
    let host_label = active_host_label(view);
    let subtitle = format!("{} · runs on {host_label}", harness.label);
    let icon = harness.icon.as_deref().unwrap_or("terminal");
    let mut children = vec![
        sheet_header(icon, &format!("Connect {}", integration.name), &subtitle, true),
        UiNode::Divider,
    ];
    if let Some(err) = error {
        children.push(auth_error_box(err));
    }
    if let Some(att) = attempt {
        children.extend(oauth_attempt_body(harness, integration, att));
        return children;
    }
    children.extend(method_chooser_body(harness, integration));
    children
}

fn method_chooser_body(
    harness: &AcpHarnessProfile,
    integration: &AcpIntegrationInfo,
) -> Vec<UiNode> {
    let mut nodes = Vec::new();
    let oauth_methods: Vec<&AcpIntegrationMethod> = integration
        .methods
        .iter()
        .filter(|m| m.kind == AcpIntegrationMethodKind::OAuth)
        .collect();
    let key_method = integration
        .methods
        .iter()
        .find(|m| m.kind == AcpIntegrationMethodKind::Key);
    if !oauth_methods.is_empty() {
        for (idx, method) in oauth_methods.iter().enumerate() {
            nodes.push(oauth_method_block(harness, integration, method, idx == 0));
        }
    }
    if let Some(km) = key_method {
        if !oauth_methods.is_empty() {
            nodes.push(UiNode::Divider);
            nodes.push(text("Or connect with an API key", TextSize::Xs, UiTone::Muted));
        }
        nodes.push(key_method_block(harness, integration, km, oauth_methods.is_empty()));
    }
    if !integration.connections.is_empty() {
        nodes.push(UiNode::Divider);
        nodes.push(existing_connections_block(harness, integration));
    }
    nodes
}

fn oauth_method_block(
    harness: &AcpHarnessProfile,
    integration: &AcpIntegrationInfo,
    method: &AcpIntegrationMethod,
    is_primary: bool,
) -> UiNode {
    let (form_nodes, field_ids) = render_visible_form_fields(
        &harness.id,
        &integration.id,
        &method.id,
        &method.form,
        "start_integration_oauth",
    );
    let btn = Btn::ui(
        format!("compute-int-oauth-{}-{}-{}", harness.id, integration.id, method.id),
        "start_integration_oauth",
    )
    .label(&method.label)
    .icon("external-link")
    .variant(if is_primary {
        ButtonVariant::Primary
    } else {
        ButtonVariant::Secondary
    })
    .payload(json!({
        "harness_id": harness.id,
        "integration_id": integration.id,
        "method_id": method.id,
    }))
    .fields(field_ids)
    .build();
    let mut stack = form_nodes;
    stack.push(btn);
    vcol(8, stack)
}

fn key_method_block(
    harness: &AcpHarnessProfile,
    integration: &AcpIntegrationInfo,
    method: &AcpIntegrationMethod,
    is_primary: bool,
) -> UiNode {
    let (mut form_nodes, mut field_ids) = render_visible_form_fields(
        &harness.id,
        &integration.id,
        "key",
        &method.form,
        "connect_integration_key",
    );
    let key_field = format!("compute-int-key-{}-{}", harness.id, integration.id);
    field_ids.push(key_field.clone());
    let input = UiNode::TextInput {
        field_id: key_field,
        placeholder: format!("Paste {} API key...", integration.name),
        value: String::new(),
        icon: Some("key".to_owned()),
        shortcut_hint: None,
        masked: true,
        service: UI_SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        submit_action: Some("connect_integration_key".to_owned()),
    };
    let save = Btn::ui(
        format!("compute-int-key-save-{}-{}", harness.id, integration.id),
        "connect_integration_key",
    )
    .label("Connect")
    .variant(if is_primary {
        ButtonVariant::Primary
    } else {
        ButtonVariant::Secondary
    })
    .payload(json!({
        "harness_id": harness.id,
        "integration_id": integration.id,
    }))
    .fields(field_ids)
    .build();
    form_nodes.push(input_with_action(input, save));
    vcol(8, form_nodes)
}

fn render_visible_form_fields(
    harness_id: &str,
    integration_id: &str,
    method_id: &str,
    fields: &[AcpIntegrationFormField],
    submit_action: &str,
) -> (Vec<UiNode>, Vec<String>) {
    let mut nodes = Vec::new();
    let mut ids = Vec::new();
    for field in fields {
        if field.hidden {
            continue;
        }
        let field_id = format!(
            "compute-int-form-{harness_id}-{integration_id}-{method_id}-{}",
            field.key
        );
        let default_val = field
            .default_value
            .clone()
            .or_else(|| field.choices.first().map(|c| c.value.clone()))
            .unwrap_or_default();
        let placeholder = field.placeholder.clone().unwrap_or_else(|| {
            if !field.choices.is_empty() {
                field
                    .choices
                    .iter()
                    .map(|c| c.value.as_str())
                    .collect::<Vec<_>>()
                    .join(" / ")
            } else {
                field.label.clone()
            }
        });
        nodes.push(vcol(
            4,
            vec![
                text(&field.label, TextSize::Xs, UiTone::Muted),
                UiNode::TextInput {
                    field_id: field_id.clone(),
                    placeholder,
                    value: default_val,
                    icon: None,
                    shortcut_hint: None,
                    masked: false,
                    service: UI_SERVICE.to_owned(),
                    plugin_id: ID.to_owned(),
                    submit_action: Some(submit_action.to_owned()),
                },
            ],
        ));
        ids.push(field_id);
    }
    (nodes, ids)
}

fn oauth_attempt_body(
    harness: &AcpHarnessProfile,
    integration: &AcpIntegrationInfo,
    attempt: &AcpAuthAttempt,
) -> Vec<UiNode> {
    let mut nodes = Vec::new();
    if let Some(detail) = &attempt.detail {
        nodes.push(text(detail, TextSize::Sm, UiTone::Muted));
    }
    if let Some(code) = &attempt.user_code {
        nodes.push(UiNode::Code {
            value: code.clone(),
            language: Some("text".to_owned()),
        });
    }
    if let Some(url) = &attempt.verification_url {
        nodes.push(open_link_block(url));
    }
    if attempt.challenge_kind == AcpAuthChallengeKind::PasteCodeBack {
        nodes.push(paste_oauth_code_form(&harness.id, &attempt.attempt_id));
    } else {
        nodes.push(hrow(
            10,
            Justify::Between,
            vec![
                UiNode::Spinner {
                    label: Some(format!(
                        "Waiting for {} authorization...",
                        integration.name
                    )),
                    size: Some(16),
                },
                poll_button(&attempt.attempt_id, "Check status"),
            ],
        ));
        let has_loopback = attempt
            .verification_url
            .as_deref()
            .is_some_and(|u| crate::loopback::extract_loopback_redirect(u).is_some());
        if has_loopback {
            nodes.push(loopback_fallback_paste(harness, &attempt.attempt_id));
        }
    }
    nodes.push(hrow(
        8,
        Justify::Start,
        vec![
            Btn::ui("compute-int-back", "reset_integration_attempt")
                .label("Choose another method")
                .variant(ButtonVariant::Ghost)
                .build(),
        ],
    ));
    nodes
}

fn paste_oauth_code_form(harness_id: &str, attempt_id: &str) -> UiNode {
    let field_id = format!("compute-code-{harness_id}");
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
        .label("Verify & Connect")
        .variant(ButtonVariant::Primary)
        .payload(json!({
            "harness_id": harness_id,
            "attempt_id": attempt_id,
        }))
        .fields(vec![field_id])
        .build();
    vcol(
        6,
        vec![
            text("Authorization code", TextSize::Xs, UiTone::Muted),
            input_with_action(input, submit),
        ],
    )
}

fn existing_connections_block(
    harness: &AcpHarnessProfile,
    integration: &AcpIntegrationInfo,
) -> UiNode {
    let mut stack = vec![bold("Connected credentials", TextSize::Xs, UiTone::Muted)];
    stack.extend(
        integration
            .connections
            .iter()
            .map(|conn| existing_connection_row(&harness.id, conn)),
    );
    vcol(6, stack)
}

fn existing_connection_row(
    harness_id: &str,
    conn: &nacho_contracts::acp_remote::AcpIntegrationConnection,
) -> UiNode {
    let mut right = Vec::new();
    if conn.removable {
        right.push(
            Btn::ui(
                format!("compute-sheet-disc-{}", conn.id),
                "disconnect_integration",
            )
            .label("Disconnect")
            .variant(ButtonVariant::Danger)
            .payload(json!({
                "harness_id": harness_id,
                "credential_id": conn.id,
            }))
            .build(),
        );
    }
    boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            gap: Some(10),
            padding_x: Some(10),
            padding_y: Some(8),
            bg: Some(SurfaceBg::Card),
            border: Some(BorderSide::All),
            radius: Some(8),
            ..NodeStyle::default()
        },
        vec![
            vcol(
                1,
                vec![
                    bold(&conn.label, TextSize::Xs, UiTone::Default),
                    text(
                        conn.method.as_deref().unwrap_or("Connected"),
                        TextSize::Xs,
                        UiTone::Muted,
                    ),
                ],
            ),
            hrow(6, Justify::End, right),
        ],
    )
}
