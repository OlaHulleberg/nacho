use nacho_contracts::acp_remote::{
    AcpAuthAttempt, AcpAuthChallengeKind, AcpAuthState, AcpHarnessProfile,
};
use nacho_contracts::ui::{
    Axis, BorderSide, ButtonVariant, Justify, NodeStyle, PositionSpec, SurfaceBg, TextSize,
    UiActionTarget, UiNode, UiTone,
};
use serde_json::{Value, json};

use crate::manifest::{ID, UI_SERVICE};
use crate::model::ComputeView;
use crate::state::{ActiveSheet, ComputeUiState};
use crate::ui::integration_sheet;
use crate::ui::primitives::{
    Btn, bold, boxed, hrow, icon_badge, input_with_action, mono, text, vcol,
};
use crate::ui::provider_sheet;

pub(crate) fn render_overlay(view: &ComputeView, ui_state: &ComputeUiState) -> UiNode {
    let Some(sheet) = &ui_state.active_sheet else {
        return UiNode::Spacer;
    };
    let Some(content) = render_sheet_content(view, sheet, ui_state.saved_field.as_deref()) else {
        return UiNode::Spacer;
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
        children: vec![sheet_frame(
            content,
            matches!(sheet, ActiveSheet::Provider { .. }),
        )],
    }
}

fn render_provider_sheet(
    view: &ComputeView,
    key: &str,
    state: provider_sheet::ProviderSheetState<'_>,
) -> Option<Vec<UiNode>> {
    view.find_row(key)
        .map(|row| provider_sheet::render(row, view, state))
}

fn render_sheet_content(
    view: &ComputeView,
    sheet: &ActiveSheet,
    saved: Option<&str>,
) -> Option<Vec<UiNode>> {
    match sheet {
        ActiveSheet::Provider {
            key,
            connect_probe,
            feedback,
            confirming_disconnect,
        } => render_provider_sheet(
            view,
            key,
            provider_sheet::ProviderSheetState {
                probe: connect_probe.as_ref(),
                feedback: feedback.as_ref(),
                saved,
                confirming_disconnect: *confirming_disconnect,
            },
        ),
        ActiveSheet::HarnessAuth {
            harness_id,
            attempt,
            error,
        } => {
            let harness = view
                .acp
                .as_ref()?
                .harnesses
                .iter()
                .find(|h| h.id == *harness_id)?;
            Some(harness_auth_sheet(
                view,
                harness,
                attempt.as_ref(),
                error.as_deref(),
            ))
        }
        ActiveSheet::IntegrationConnect { .. } => render_integration_sheet(view, sheet),
    }
}

fn render_integration_sheet(view: &ComputeView, sheet: &ActiveSheet) -> Option<Vec<UiNode>> {
    let ActiveSheet::IntegrationConnect {
        harness_id,
        integration_id,
        starting,
        attempt,
        error,
    } = sheet
    else {
        return None;
    };
    if *starting
        || error
            .as_deref()
            .is_some_and(crate::auth_actions::transport_error)
    {
        return Some(integration_progress(view, error.as_deref()));
    }
    let harness = view
        .acp
        .as_ref()?
        .harnesses
        .iter()
        .find(|h| h.id == *harness_id)?;
    let integration = view
        .integrations_for(harness_id)?
        .integrations
        .iter()
        .find(|i| i.id == *integration_id)?;
    Some(integration_sheet::render(
        view,
        harness,
        integration,
        attempt.as_ref(),
        error.as_deref(),
    ))
}

fn integration_progress(view: &ComputeView, error: Option<&str>) -> Vec<UiNode> {
    let mut body = vec![
        sheet_header("link", "Connect provider", &active_host_label(view), true),
        UiNode::Divider,
    ];
    if let Some(err) = error {
        body.extend(auth_error(view, err));
        body.push(
            Btn::ui("compute-int-back", "reset_integration_attempt")
                .label("Choose another method")
                .build(),
        );
    } else {
        body.push(UiNode::Spinner {
            label: Some("Preparing sign-in…".to_owned()),
            size: Some(16),
        });
    }
    body
}

fn sheet_frame(inner: Vec<UiNode>, provider: bool) -> UiNode {
    let mut content = inner.into_iter();
    let mut frame: Vec<_> = content.by_ref().take(2).collect();
    frame.push(boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(12),
            flex_grow: Some(1),
            overflow: Some(nacho_contracts::ui::OverflowMode::ScrollY),
            ..Default::default()
        },
        content.collect(),
    ));
    if !provider {
        frame.push(hrow(
            8,
            Justify::End,
            vec![
                Btn::ui("compute-cancel", "close_sheet")
                    .label("Cancel")
                    .variant(ButtonVariant::Secondary)
                    .build(),
            ],
        ));
    }
    frame.push(close_button());
    boxed(
        NodeStyle {
            position: Some(PositionSpec::Relative),
            axis: Axis::Vertical,
            width: Some(520),
            height: Some(if provider { 504 } else { 364 }),
            padding_x: Some(20),
            padding_y: Some(18),
            gap: Some(14),
            bg: Some(SurfaceBg::Panel),
            border: Some(BorderSide::All),
            radius: Some(12),
            ..NodeStyle::default()
        },
        frame,
    )
}

pub(crate) fn sheet_header(icon: &str, title: &str, subtitle: &str, active: bool) -> UiNode {
    let left = hrow(
        10,
        Justify::Start,
        vec![
            icon_badge(icon, active),
            vcol(
                2,
                vec![
                    bold(title, TextSize::Base, UiTone::Default),
                    text(subtitle, TextSize::Xs, UiTone::Muted),
                ],
            ),
        ],
    );
    let space = boxed(
        NodeStyle {
            width: Some(64),
            ..Default::default()
        },
        Vec::new(),
    );
    hrow(8, Justify::Between, vec![left, space])
}

fn close_button() -> UiNode {
    let close = Btn::ui("compute-sheet-close", "close_sheet")
        .label("Close")
        .tooltip("Close")
        .variant(ButtonVariant::Ghost)
        .build();
    boxed(
        NodeStyle {
            position: Some(PositionSpec::Absolute {
                top: Some(20),
                right: Some(16),
                bottom: None,
                left: None,
            }),
            ..Default::default()
        },
        vec![close],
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
    let icon = harness.icon.as_deref().unwrap_or("terminal");
    let mut children = vec![
        sheet_header(
            icon,
            &format!("Sign in to {}", harness.label),
            &subtitle,
            true,
        ),
        UiNode::Divider,
    ];
    if let Some(err) = error {
        children.extend(auth_error(view, err));
    }
    let existing = view.auth_for(&harness.id);
    if existing.is_some_and(|st| st.state == AcpAuthState::SignedIn) && attempt.is_none() {
        children.extend(signed_in_body(harness, existing));
    } else if error.is_some()
        && harness
            .auth
            .as_ref()
            .is_some_and(|s| s.challenge_kind != AcpAuthChallengeKind::Secret)
    {
        children.push(
            Btn::ui(format!("compute-retry-auth-{}", harness.id), "sign_in")
                .label("Try again")
                .icon("refresh-cw")
                .variant(ButtonVariant::Secondary)
                .payload(json!({ "harness_id": harness.id }))
                .build(),
        );
    } else if let Some(spec) = &harness.auth {
        let host_status = active_host_progress(view);
        children.extend(challenge_body(
            harness,
            spec.challenge_kind,
            attempt,
            host_status.as_deref(),
        ));
    } else {
        children.push(text(
            "Sign-in for this harness is managed directly on the compute host.",
            TextSize::Sm,
            UiTone::Muted,
        ));
    }
    children
}

pub(crate) fn auth_error(view: &ComputeView, err: &str) -> Vec<UiNode> {
    let Some(host) = view.active_acp_host() else {
        return vec![auth_error_box("The selected host is unavailable.")];
    };
    if !crate::auth_actions::transport_error(err) {
        return vec![auth_error_box(
            "Sign-in failed. Check your account and try again.",
        )];
    }
    let mut nodes = vec![auth_error_box(&format!(
        "Could not reach {}. Check the host address and try again.",
        host.label
    ))];
    if let Some(row) = view.rows.iter().find(|r| r.acp_host.as_ref() == Some(host)) {
        nodes.push(
            Btn::ui("compute-edit-host", "open_provider")
                .label("Edit host")
                .variant(ButtonVariant::Primary)
                .payload(json!({"key":row.key}))
                .build(),
        );
    }
    let mut details = vec![text(err, TextSize::Xs, UiTone::Muted)];
    if let Some(origin) = crate::connection::host_origin(host) {
        details.push(mono(&origin, TextSize::Xs, UiTone::Muted));
    }
    nodes.push(UiNode::Collapsible {
        id: "compute-error-details".to_owned(),
        title: "Connection details".to_owned(),
        subtitle: None,
        trailing: None,
        icon: None,
        tone: UiTone::Muted,
        default_open: false,
        live: false,
        children: details,
    });
    nodes
}

fn auth_error_box(err: &str) -> UiNode {
    boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(nacho_contracts::ui::Align::Center),
            gap: Some(8),
            padding_x: Some(12),
            padding_y: Some(10),
            bg: Some(SurfaceBg::Card),
            border: Some(BorderSide::All),
            radius: Some(8),
            ..NodeStyle::default()
        },
        vec![
            UiNode::Icon {
                name: "circle-alert".to_owned(),
                size: Some(14),
                tone: UiTone::Danger,
                color: None,
            },
            text(err, TextSize::Xs, UiTone::Danger),
        ],
    )
}

fn signed_in_body(
    harness: &AcpHarnessProfile,
    status: Option<&nacho_contracts::acp_remote::AcpAuthStatus>,
) -> Vec<UiNode> {
    let who = status
        .and_then(|s| s.identity.clone())
        .unwrap_or_else(|| "Authenticated on active host".to_owned());
    let recheck = Btn::ui(
        format!("compute-recheck-{}", harness.id),
        "check_harness_auth",
    )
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
        hrow(8, Justify::Start, vec![recheck, sign_out]),
    ]
}

fn challenge_body(
    harness: &AcpHarnessProfile,
    kind: AcpAuthChallengeKind,
    attempt: Option<&AcpAuthAttempt>,
    host_status: Option<&str>,
) -> Vec<UiNode> {
    let hint = harness
        .auth
        .as_ref()
        .and_then(|s| s.prompt_hint.as_deref())
        .unwrap_or("Complete sign-in in your browser.");
    match kind {
        AcpAuthChallengeKind::Secret => secret_challenge_body(harness, hint),
        AcpAuthChallengeKind::PasteCodeBack => {
            paste_code_challenge_body(harness, hint, attempt, host_status)
        }
        AcpAuthChallengeKind::EnterCodeOnSite => {
            device_code_challenge_body(harness, hint, attempt, host_status)
        }
        AcpAuthChallengeKind::AwaitApproval => {
            approval_challenge_body(harness, hint, attempt, host_status)
        }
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
    let save = Btn::ui(
        format!("compute-save-key-{}", harness.id),
        "submit_harness_key",
    )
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
                input_with_action(input, save),
            ],
        ),
    ]
}

fn paste_code_challenge_body(
    harness: &AcpHarnessProfile,
    hint: &str,
    attempt: Option<&AcpAuthAttempt>,
    host_status: Option<&str>,
) -> Vec<UiNode> {
    let mut nodes = vec![text(hint, TextSize::Sm, UiTone::Muted)];
    let action = match attempt {
        Some(att) if att.verification_url.is_some() => open_link_block(),
        Some(att) => poll_button(&att.attempt_id, "Refresh link"),
        None => UiNode::Spinner {
            label: Some(host_status.unwrap_or("Preparing sign-in…").to_owned()),
            size: Some(16),
        },
    };
    nodes.push(boxed(
        NodeStyle {
            height: Some(36),
            axis: Axis::Vertical,
            justify: Some(Justify::Center),
            ..Default::default()
        },
        vec![action],
    ));
    nodes.push(paste_code_form(
        &harness.id,
        attempt.map(|a| a.attempt_id.as_str()),
    ));
    nodes
}

fn paste_code_form(harness_id: &str, attempt_id: Option<&str>) -> UiNode {
    let field_id = format!("compute-code-{harness_id}");
    let input = UiNode::TextInput {
        field_id: field_id.clone(),
        placeholder: "Paste authorization code from browser".to_owned(),
        value: String::new(),
        icon: Some("key".to_owned()),
        shortcut_hint: None,
        masked: true,
        service: UI_SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        submit_action: Some("submit_harness_code".to_owned()),
    };
    let submit = Btn::ui("compute-submit-code", "submit_harness_code")
        .label("Verify & Sign in")
        .disabled(attempt_id.is_none())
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

fn device_code_challenge_body(
    _harness: &AcpHarnessProfile,
    hint: &str,
    attempt: Option<&AcpAuthAttempt>,
    host_status: Option<&str>,
) -> Vec<UiNode> {
    let mut nodes = vec![text(hint, TextSize::Sm, UiTone::Muted)];
    let Some(att) = attempt else {
        nodes.push(UiNode::Spinner {
            label: Some(
                host_status
                    .unwrap_or("Preparing host and requesting device code...")
                    .to_owned(),
            ),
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
    if att.verification_url.is_some() {
        nodes.push(open_link_block());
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

fn approval_challenge_body(
    harness: &AcpHarnessProfile,
    hint: &str,
    attempt: Option<&AcpAuthAttempt>,
    host_status: Option<&str>,
) -> Vec<UiNode> {
    let mut nodes = vec![text(hint, TextSize::Sm, UiTone::Muted)];
    let Some(att) = attempt else {
        nodes.push(UiNode::Spinner {
            label: Some(
                host_status
                    .unwrap_or("Preparing host and starting sign-in...")
                    .to_owned(),
            ),
            size: Some(16),
        });
        return nodes;
    };
    let has_loopback = att
        .verification_url
        .as_deref()
        .is_some_and(|u| crate::loopback::extract_loopback_redirect(u).is_some());
    if att.verification_url.is_some() {
        nodes.push(open_link_block());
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
    if has_loopback {
        nodes.push(loopback_fallback_paste(harness, &att.attempt_id));
    }
    nodes
}

pub(crate) fn loopback_fallback_paste(harness: &AcpHarnessProfile, attempt_id: &str) -> UiNode {
    let field_id = format!("compute-code-{}", harness.id);
    let input = UiNode::TextInput {
        field_id: field_id.clone(),
        placeholder: "Paste the localhost callback URL from your browser".to_owned(),
        value: String::new(),
        icon: Some("link".to_owned()),
        shortcut_hint: None,
        masked: true,
        service: UI_SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        submit_action: Some("submit_harness_code".to_owned()),
    };
    let submit = Btn::ui(
        format!("compute-submit-code-{}", harness.id),
        "submit_harness_code",
    )
    .label("Finish")
    .variant(ButtonVariant::Secondary)
    .payload(json!({
        "harness_id": harness.id,
        "attempt_id": attempt_id,
    }))
    .fields(vec![field_id])
    .build();
    UiNode::Collapsible {
        id: format!("compute-loopback-fallback-{}", harness.id),
        title: "Browser didn't redirect back automatically?".to_owned(),
        subtitle: None,
        trailing: None,
        icon: None,
        tone: UiTone::Muted,
        default_open: false,
        live: false,
        children: vec![input_with_action(input, submit)],
    }
}

pub(crate) fn open_link_block() -> UiNode {
    Btn::ui("compute-open-auth-url", "open_auth_url")
        .label("Open sign-in link")
        .icon("external-link")
        .variant(ButtonVariant::Secondary)
        .build()
}

pub(crate) fn poll_button(attempt_id: &str, label: &str) -> UiNode {
    Btn::ui("compute-poll-auth", "poll_harness_auth")
        .label(label)
        .icon("refresh-cw")
        .variant(ButtonVariant::Secondary)
        .payload(json!({ "attempt_id": attempt_id }))
        .build()
}

pub(crate) fn active_host_label(view: &ComputeView) -> String {
    let Some(acp) = &view.acp else {
        return "compute host".to_owned();
    };
    acp.hosts
        .iter()
        .find(|h| h.id == acp.active_host_id)
        .map_or_else(|| acp.active_host_id.clone(), |h| h.label.clone())
}

fn active_host_progress(view: &ComputeView) -> Option<String> {
    view.active_acp_host()
        .map(|h| format!("Contacting {}…", h.label))
}
