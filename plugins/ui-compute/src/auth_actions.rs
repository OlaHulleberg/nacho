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
use crate::host::{Host, HostError, call_json, call_void};
use crate::loopback;
use crate::model;
use crate::state::{self, ActiveSheet};

pub(crate) async fn open_harness_auth<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(harness_id) = payload.get("harness_id").and_then(Value::as_str) else {
        return Ok(failed("Missing harness_id".to_owned()));
    };
    let view = model::load(host).await;
    let mut ui_state = state::load(host).await;
    let already_signed_in = view
        .auth_for(harness_id)
        .is_some_and(|st| st.state == AcpAuthState::SignedIn);
    let challenge = view
        .acp
        .as_ref()
        .and_then(|a| a.harnesses.iter().find(|h| h.id == harness_id))
        .and_then(|h| h.auth.as_ref())
        .map(|s| s.challenge_kind);
    ui_state.active_sheet = Some(ActiveSheet::HarnessAuth {
        harness_id: harness_id.to_owned(),
        attempt: None,
        error: None,
    });
    state::save(host, &ui_state).await?;
    emit_updated(host).await?;
    if already_signed_in || matches!(challenge, None | Some(AcpAuthChallengeKind::Secret)) {
        return Ok(ok_res(None));
    }
    let (attempt, error) = match call_json::<_, _, AcpAuthAttempt>(
        host,
        services::ACP_REMOTE,
        "start_auth",
        &AcpHarnessAuthReq {
            harness_id: harness_id.to_owned(),
        },
    )
    .await
    {
        Ok(att) => (Some(att), None),
        Err(err) => (None, Some(clean_error(&err.message))),
    };
    ui_state.active_sheet = Some(ActiveSheet::HarnessAuth {
        harness_id: harness_id.to_owned(),
        attempt,
        error,
    });
    state::save(host, &ui_state).await?;
    emit_updated(host).await?;
    Ok(ok_res(None))
}

fn clean_error(msg: &str) -> String {
    if let Some(rest) = msg.strip_prefix("plugin error [")
        && let Some((_, tail)) = rest.split_once("]: ")
    {
        return tail.trim().to_owned();
    }
    msg.trim().to_owned()
}

pub(crate) async fn poll_harness_auth<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let mut ui_state = state::load(host).await;
    let attempt_id = payload
        .get("attempt_id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| current_attempt_id(&ui_state));
    let Some(attempt_id) = attempt_id else {
        return Ok(failed("No active sign-in attempt".to_owned()));
    };
    match call_json::<_, _, AcpAuthAttempt>(
        host,
        services::ACP_REMOTE,
        "poll_auth",
        &AcpAuthPollReq { attempt_id },
    )
    .await
    {
        Ok(att) => apply_attempt_result(host, &mut ui_state, att).await,
        Err(err) => {
            set_sheet_error(&mut ui_state, err.message.clone());
            state::save(host, &ui_state).await?;
            emit_updated(host).await?;
            Ok(failed(err.message))
        }
    }
}

pub(crate) async fn submit_harness_code<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let mut ui_state = state::load(host).await;
    let Some(code) = extract_input(payload, "code") else {
        return Ok(failed("Paste the authorization code from your browser".to_owned()));
    };
    let attempt_id = payload
        .get("attempt_id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| current_attempt_id(&ui_state));
    let Some(attempt_id) = attempt_id else {
        return Ok(failed("No active sign-in attempt".to_owned()));
    };
    match call_json::<_, _, AcpAuthAttempt>(
        host,
        services::ACP_REMOTE,
        "submit_auth",
        &AcpAuthSubmitReq {
            attempt_id,
            response: code,
        },
    )
    .await
    {
        Ok(att) => apply_attempt_result(host, &mut ui_state, att).await,
        Err(err) => {
            set_sheet_error(&mut ui_state, err.message.clone());
            state::save(host, &ui_state).await?;
            emit_updated(host).await?;
            Ok(failed(err.message))
        }
    }
}

pub(crate) async fn submit_harness_key<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let mut ui_state = state::load(host).await;
    let harness_id = payload
        .get("harness_id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| current_harness_id(&ui_state));
    let Some(harness_id) = harness_id else {
        return Ok(failed("Missing harness_id".to_owned()));
    };
    let Some(secret) = extract_input(payload, "secret") else {
        return Ok(failed("Enter an API key".to_owned()));
    };
    match call_json::<_, _, AcpAuthStatus>(
        host,
        services::ACP_REMOTE,
        "set_auth_key",
        &AcpAuthSetKeyReq {
            harness_id: harness_id.clone(),
            secret,
        },
    )
    .await
    {
        Ok(_) => {
            ui_state.active_sheet = None;
            ui_state.banner = Some(format!("Signed in to {harness_id}"));
            state::save(host, &ui_state).await?;
            emit_updated(host).await?;
            Ok(ok_res(ui_state.banner.clone()))
        }
        Err(err) => {
            set_sheet_error(&mut ui_state, err.message.clone());
            state::save(host, &ui_state).await?;
            emit_updated(host).await?;
            Ok(failed(err.message))
        }
    }
}

pub(crate) async fn check_harness_auth<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(harness_id) = payload.get("harness_id").and_then(Value::as_str) else {
        return Ok(failed("Missing harness_id".to_owned()));
    };
    match call_json::<_, _, AcpAuthStatus>(
        host,
        services::ACP_REMOTE,
        "auth_status",
        &AcpHarnessAuthReq {
            harness_id: harness_id.to_owned(),
        },
    )
    .await
    {
        Ok(st) => {
            let mut ui_state = state::load(host).await;
            ui_state.banner = Some(st.detail.unwrap_or_else(|| "Checked sign-in status".to_owned()));
            state::save(host, &ui_state).await?;
            emit_updated(host).await?;
            Ok(ok_res(ui_state.banner.clone()))
        }
        Err(err) => Ok(failed(err.message)),
    }
}

pub(crate) async fn logout_harness<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(harness_id) = payload.get("harness_id").and_then(Value::as_str) else {
        return Ok(failed("Missing harness_id".to_owned()));
    };
    match call_json::<_, _, AcpAuthStatus>(
        host,
        services::ACP_REMOTE,
        "logout_auth",
        &AcpHarnessAuthReq {
            harness_id: harness_id.to_owned(),
        },
    )
    .await
    {
        Ok(_) => {
            let mut ui_state = state::load(host).await;
            ui_state.active_sheet = None;
            ui_state.banner = Some(format!("Signed out of {harness_id}"));
            state::save(host, &ui_state).await?;
            emit_updated(host).await?;
            Ok(ok_res(ui_state.banner.clone()))
        }
        Err(err) => Ok(failed(err.message)),
    }
}

pub(crate) async fn open_auth_url<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(url) = payload.get("url").and_then(Value::as_str) else {
        return Ok(failed("Missing sign-in URL".to_owned()));
    };
    let ui_state = state::load(host).await;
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
    if let Err(err) = call_void(host, services::BROWSER_AUTH, "open_url", &req).await {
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
        return Ok(failed(format!(
            "Could not launch browser ({}); copy the link below instead.",
            err.message
        )));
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
    let mut ui_state = state::load(host).await;
    match call_json::<_, _, AcpAuthAttempt>(
        host,
        services::ACP_REMOTE,
        "submit_auth",
        &AcpAuthSubmitReq {
            attempt_id: attempt_id.to_owned(),
            response: callback_url,
        },
    )
    .await
    {
        Ok(att) => apply_attempt_result(host, &mut ui_state, att).await,
        Err(err) => {
            set_sheet_error(&mut ui_state, clean_error(&err.message));
            state::save(host, &ui_state).await?;
            emit_updated(host).await?;
            Ok(failed(clean_error(&err.message)))
        }
    }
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

async fn apply_attempt_result<H: Host>(
    host: &H,
    ui_state: &mut state::ComputeUiState,
    attempt: AcpAuthAttempt,
) -> Result<UiActionRes, HostError> {
    let msg = match attempt.state {
        AcpAuthState::SignedIn => {
            let who = attempt
                .identity
                .clone()
                .unwrap_or_else(|| attempt.harness_id.clone());
            ui_state.active_sheet = None;
            ui_state.banner = Some(format!("Connected {who}"));
            ui_state.banner.clone()
        }
        AcpAuthState::Error => {
            let err = attempt
                .detail
                .clone()
                .unwrap_or_else(|| "Sign-in failed".to_owned());
            update_sheet_attempt(ui_state, attempt, Some(err.clone()));
            Some(err)
        }
        _ => {
            update_sheet_attempt(ui_state, attempt, None);
            None
        }
    };
    state::save(host, ui_state).await?;
    emit_updated(host).await?;
    Ok(ok_res(msg))
}

fn update_sheet_attempt(
    ui_state: &mut state::ComputeUiState,
    attempt: AcpAuthAttempt,
    error: Option<String>,
) {
    match &mut ui_state.active_sheet {
        Some(ActiveSheet::IntegrationConnect {
            attempt: slot,
            error: err_slot,
            ..
        }) => {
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

fn current_attempt_id(ui_state: &state::ComputeUiState) -> Option<String> {
    match &ui_state.active_sheet {
        Some(
            ActiveSheet::HarnessAuth {
                attempt: Some(att), ..
            }
            | ActiveSheet::IntegrationConnect {
                attempt: Some(att), ..
            },
        ) if att.state == AcpAuthState::Pending => Some(att.attempt_id.clone()),
        _ => None,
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
    match &mut ui_state.active_sheet {
        Some(ActiveSheet::HarnessAuth { error, .. })
        | Some(ActiveSheet::IntegrationConnect { error, .. }) => {
            *error = Some(message);
        }
        _ => {}
    }
}
