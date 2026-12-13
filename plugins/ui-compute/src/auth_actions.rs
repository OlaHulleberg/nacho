use nacho_contracts::acp_remote::{
    AcpAuthAttempt, AcpAuthChallengeKind, AcpAuthPollReq, AcpAuthSetKeyReq, AcpAuthState,
    AcpAuthStatus, AcpAuthSubmitReq, AcpHarnessAuthReq,
};
use nacho_contracts::browser_auth::{
    AwaitLoopbackReq, AwaitLoopbackRes, CancelLoopbackReq, OpenUrlReq, StartLoopbackReq,
    StartLoopbackRes,
};
use nacho_contracts::services;
use nacho_contracts::ui::UiActionRes;
use serde_json::Value;

use crate::api::{emit_updated, extract_input, failed, ok_res};
use crate::connection::Contact;
use crate::host::{Host, HostError, call_json, call_void};
use crate::loopback;
use crate::model;
use crate::state::{self, ActiveSheet, ComputeUiState};

pub(crate) async fn open_harness_auth<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(id) = payload.get("harness_id").and_then(Value::as_str) else {
        return Ok(failed("Missing harness_id".to_owned()));
    };
    let view = model::load(host).await;
    let mut ui = state::load(host).await;
    let challenge = view
        .acp
        .as_ref()
        .and_then(|a| a.harnesses.iter().find(|h| h.id == id))
        .and_then(|h| h.auth.as_ref())
        .map(|s| s.challenge_kind);
    let old = ui.clone();
    ui.replace_sheet(Some(ActiveSheet::HarnessAuth {
        harness_id: id.to_owned(),
        attempt: None,
        error: None,
    }));
    publish(host, &ui).await?;
    cancel_pending_if_any(host, &old).await;
    if view
        .auth_for(id)
        .is_some_and(|s| s.state == AcpAuthState::SignedIn)
        || matches!(challenge, None | Some(AcpAuthChallengeKind::Secret))
    {
        return Ok(ok_res(None));
    }
    let result = call_json(
        host,
        services::ACP_REMOTE,
        "start_auth",
        &AcpHarnessAuthReq {
            harness_id: id.to_owned(),
        },
    )
    .await;
    finish_attempt(host, &ui, result).await
}

pub(crate) async fn poll_harness_auth<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let ui = state::load(host).await;
    let Some(attempt_id) = matching_attempt(&ui, payload) else {
        return Ok(ok_res(None));
    };
    let result = call_json(
        host,
        services::ACP_REMOTE,
        "poll_auth",
        &AcpAuthPollReq { attempt_id },
    )
    .await;
    finish_attempt(host, &ui, result).await
}

pub(crate) async fn submit_harness_code<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let ui = state::load(host).await;
    let Some(attempt_id) = matching_attempt(&ui, payload) else {
        return Ok(ok_res(None));
    };
    let Some(response) = extract_input(payload, "code") else {
        return Ok(failed(
            "Paste the authorization code from your browser".to_owned(),
        ));
    };
    let result = call_json(
        host,
        services::ACP_REMOTE,
        "submit_auth",
        &AcpAuthSubmitReq {
            attempt_id,
            response,
        },
    )
    .await;
    finish_attempt(host, &ui, result).await
}

pub(crate) async fn submit_harness_key<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let ui = state::load(host).await;
    let Some(ActiveSheet::HarnessAuth { harness_id, .. }) = &ui.active_sheet else {
        return Ok(ok_res(None));
    };
    let Some(secret) = extract_input(payload, "secret") else {
        return Ok(failed("Enter an API key".to_owned()));
    };
    let result = call_json::<_, _, AcpAuthStatus>(
        host,
        services::ACP_REMOTE,
        "set_auth_key",
        &AcpAuthSetKeyReq {
            harness_id: harness_id.clone(),
            secret,
        },
    )
    .await
    .map(|s| s.state == AcpAuthState::SignedIn);
    finish_key(host, &ui, result).await
}

pub(crate) async fn finish_key<H: Host>(
    host: &H,
    ui: &ComputeUiState,
    result: Result<bool, HostError>,
) -> Result<UiActionRes, HostError> {
    let view = model::load(host).await;
    let mut current = state::load(host).await;
    if !same_request(ui, &current) {
        return Ok(ok_res(None));
    }
    match result {
        Ok(true) => current.replace_sheet(None),
        Ok(false) => set_sheet_error(&mut current, "The key was not accepted.".to_owned()),
        Err(e) => set_sheet_error(&mut current, safe_error(&e.message)),
    }
    record_result(&view, &mut current);
    publish(host, &current).await?;
    Ok(ok_res(None))
}

pub(crate) async fn check_harness_auth<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    refresh_status(host, payload, "auth_status").await
}

pub(crate) async fn logout_harness<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    refresh_status(host, payload, "logout_auth").await
}

async fn refresh_status<H: Host>(
    host: &H,
    payload: &Value,
    method: &str,
) -> Result<UiActionRes, HostError> {
    let Some(id) = payload.get("harness_id").and_then(Value::as_str) else {
        return Ok(failed("Missing harness_id".to_owned()));
    };
    let ui = state::load(host).await;
    let result = call_json::<_, _, AcpAuthStatus>(
        host,
        services::ACP_REMOTE,
        method,
        &AcpHarnessAuthReq {
            harness_id: id.to_owned(),
        },
    )
    .await;
    let view = model::load(host).await;
    let mut current = state::load(host).await;
    if !same_request(&ui, &current) {
        return Ok(ok_res(None));
    }
    if method == "logout_auth" && result.is_ok() {
        current.replace_sheet(None);
    }
    if let Some(active) = view.active_acp_host() {
        current.record_contact(active, contact(&result));
    }
    current.banner = result
        .err()
        .map(|_| "Could not update the account. Check the active host.".to_owned());
    publish(host, &current).await?;
    Ok(ok_res(None))
}

pub(crate) async fn open_auth_url<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let ui_state = state::load(host).await;
    let Some(url) = pending(&ui_state)
        .and_then(|a| a.verification_url.as_deref())
        .or_else(|| payload.get("url").and_then(Value::as_str))
    else {
        return Ok(failed("Missing sign-in URL".to_owned()));
    };
    let pending_attempt = current_attempt_id(&ui_state);
    let loopback_target = pending_attempt
        .as_deref()
        .and_then(|_| loopback::extract_loopback_redirect(url));
    let started_loopback = match &loopback_target {
        Some(target) => start_local_loopback(host, target).await,
        None => None,
    };
    let req = OpenUrlReq {
        url: url.to_owned(),
    };
    if call_void(host, services::BROWSER_AUTH, "open_url", &req)
        .await
        .is_err()
    {
        if let Some(cb) = started_loopback {
            let _ = call_void(
                host,
                services::BROWSER_AUTH,
                "cancel_loopback_callback",
                &CancelLoopbackReq {
                    callback_id: cb.callback_id,
                },
            )
            .await;
        }
        return Ok(failed(
            "Could not launch browser. Check your browser settings.".to_owned(),
        ));
    }
    if let (Some(attempt_id), Some(target), Some(cb)) =
        (pending_attempt, loopback_target, started_loopback)
    {
        return relay_loopback_callback(host, &attempt_id, &target, &cb.callback_id).await;
    }
    Ok(ok_res(Some("Opened sign-in page in browser".to_owned())))
}

async fn start_local_loopback<H: Host>(
    host: &H,
    target: &loopback::LoopbackTarget,
) -> Option<StartLoopbackRes> {
    call_json(
        host,
        services::BROWSER_AUTH,
        "start_loopback_callback",
        &StartLoopbackReq {
            path: Some(target.path.clone()),
            port: Some(target.port),
        },
    )
    .await
    .ok()
}

async fn relay_loopback_callback<H: Host>(
    host: &H,
    attempt_id: &str,
    target: &loopback::LoopbackTarget,
    callback_id: &str,
) -> Result<UiActionRes, HostError> {
    let Ok(cb_res) = call_json::<_, _, AwaitLoopbackRes>(
        host,
        services::BROWSER_AUTH,
        "await_loopback_callback",
        &AwaitLoopbackReq {
            callback_id: callback_id.to_owned(),
            timeout_ms: Some(180_000),
        },
    )
    .await
    else {
        return Ok(ok_res(Some("Opened sign-in page in browser".to_owned())));
    };
    let callback_url = loopback::build_callback_url(target, &cb_res.params);
    let ui = state::load(host).await;
    if current_attempt_id(&ui).as_deref() != Some(attempt_id) {
        return Ok(ok_res(None));
    }
    let result = call_json(
        host,
        services::ACP_REMOTE,
        "submit_auth",
        &AcpAuthSubmitReq {
            attempt_id: attempt_id.to_owned(),
            response: callback_url,
        },
    )
    .await;
    finish_attempt(host, &ui, result).await
}

pub(crate) async fn cancel_pending_if_any<H: Host>(host: &H, ui_state: &state::ComputeUiState) {
    if let Some(attempt_id) = current_attempt_id(ui_state) {
        let _ = call_void(
            host,
            services::ACP_REMOTE,
            "cancel_auth",
            &AcpAuthPollReq { attempt_id },
        )
        .await;
    }
}

fn update_sheet_attempt(
    ui_state: &mut state::ComputeUiState,
    attempt: AcpAuthAttempt,
    error: Option<String>,
) {
    match &mut ui_state.active_sheet {
        Some(ActiveSheet::IntegrationConnect {
            attempt: slot,
            starting,
            error: err_slot,
            ..
        }) => {
            *starting = false;
            *slot = Some(attempt);
            *err_slot = error;
        }
        _ => {
            ui_state.active_sheet = Some(ActiveSheet::HarnessAuth {
                harness_id: attempt.harness_id.clone(),
                attempt: Some(attempt),
                error,
            });
        }
    }
}

fn current_harness_id(ui_state: &state::ComputeUiState) -> Option<String> {
    match &ui_state.active_sheet {
        Some(
            ActiveSheet::HarnessAuth { harness_id, .. }
            | ActiveSheet::IntegrationConnect { harness_id, .. },
        ) => Some(harness_id.clone()),
        _ => None,
    }
}

fn set_sheet_error(ui_state: &mut state::ComputeUiState, message: String) {
    if let Some(ActiveSheet::IntegrationConnect { starting, .. }) = &mut ui_state.active_sheet {
        *starting = false;
    }
    match &mut ui_state.active_sheet {
        Some(ActiveSheet::HarnessAuth { error, .. })
        | Some(ActiveSheet::IntegrationConnect { error, .. }) => {
            *error = Some(message);
        }
        _ => {}
    }
}

fn pending(ui: &ComputeUiState) -> Option<&AcpAuthAttempt> {
    match ui.active_sheet.as_ref()? {
        ActiveSheet::HarnessAuth {
            attempt: Some(a), ..
        }
        | ActiveSheet::IntegrationConnect {
            attempt: Some(a), ..
        } if a.state == AcpAuthState::Pending => Some(a),
        _ => None,
    }
}

fn current_attempt_id(ui: &ComputeUiState) -> Option<String> {
    pending(ui).map(|a| a.attempt_id.clone())
}

fn matching_attempt(ui: &ComputeUiState, payload: &Value) -> Option<String> {
    let id = current_attempt_id(ui)?;
    payload
        .get("attempt_id")
        .and_then(Value::as_str)
        .is_none_or(|v| v == id)
        .then_some(id)
}

fn same_request(before: &ComputeUiState, after: &ComputeUiState) -> bool {
    before.sheet_revision == after.sheet_revision && before.active_sheet == after.active_sheet
}

pub(crate) async fn finish_attempt<H: Host>(
    host: &H,
    ui: &ComputeUiState,
    result: Result<AcpAuthAttempt, HostError>,
) -> Result<UiActionRes, HostError> {
    let view = model::load(host).await;
    let mut current = state::load(host).await;
    if !same_request(ui, &current) {
        if pending(ui).is_none()
            && let Ok(att) = result
            && att.state == AcpAuthState::Pending
        {
            let _ = call_void(
                host,
                services::ACP_REMOTE,
                "cancel_auth",
                &AcpAuthPollReq {
                    attempt_id: att.attempt_id,
                },
            )
            .await;
        }
        return Ok(ok_res(None));
    }
    match result {
        Ok(att)
            if !att.host_id.is_empty()
                && view.active_acp_host().is_none_or(|h| h.id != att.host_id)
                || current_harness_id(ui).as_deref() != Some(&att.harness_id)
                || pending(ui).is_some_and(|a| a.attempt_id != att.attempt_id) =>
        {
            return Ok(ok_res(None));
        }
        Ok(att) if att.state == AcpAuthState::SignedIn => current.replace_sheet(None),
        Ok(mut att) if att.state == AcpAuthState::Pending => {
            att.detail = None;
            update_sheet_attempt(&mut current, att, None);
        }
        Ok(_) => set_sheet_error(&mut current, "Sign-in was not completed.".to_owned()),
        Err(e) => set_sheet_error(&mut current, safe_error(&e.message)),
    }
    record_result(&view, &mut current);
    publish(host, &current).await?;
    Ok(ok_res(None))
}

async fn publish<H: Host>(host: &H, ui: &ComputeUiState) -> Result<(), HostError> {
    state::save(host, ui).await?;
    emit_updated(host).await
}

const TRANSPORT: &str = "Host request failed";
fn safe_error(message: &str) -> String {
    let lower = message.to_ascii_lowercase();
    let detail = if lower.contains("timed out") || lower.contains("timeout") {
        "Request timed out"
    } else if lower.contains("refused") {
        "Connection refused"
    } else if lower.contains("dns") {
        "DNS lookup failed"
    } else if lower.contains("tls") || lower.contains("certificate") {
        "TLS handshake failed"
    } else if ["connect", "sending request", "url", "network", "transport"]
        .iter()
        .any(|s| lower.contains(s))
    {
        "Unable to send request"
    } else {
        return "Sign-in failed. Check your account and try again.".to_owned();
    };
    format!("{TRANSPORT} · {detail}")
}

pub(crate) fn transport_error(message: &str) -> bool {
    message.starts_with(TRANSPORT)
}

fn contact<T>(result: &Result<T, HostError>) -> Contact {
    match result {
        Ok(_) => Contact::Reachable,
        Err(e) if transport_error(&safe_error(&e.message)) => Contact::Unreachable,
        Err(_) => Contact::Saved,
    }
}

fn record_result(view: &model::ComputeView, ui: &mut ComputeUiState) {
    let error = match &ui.active_sheet {
        Some(
            ActiveSheet::HarnessAuth { error, .. } | ActiveSheet::IntegrationConnect { error, .. },
        ) => error.as_deref(),
        _ => None,
    };
    if let Some(active) = view.active_acp_host() {
        match error {
            None => ui.record_contact(active, Contact::Reachable),
            Some(e) if transport_error(e) => ui.record_contact(active, Contact::Unreachable),
            _ => {}
        }
    }
}
