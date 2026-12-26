mod acp_auth;
mod acp_events;
mod agent_session;
mod acp_stdio;
mod auth;
mod auth_parse;
mod batch;
mod claude_events;
mod cli_stream;
mod codex_events;
mod compaction;
mod complete;
mod decisions;
mod drain;
mod forms;
mod inbox;
mod integrations;
mod integrations_parse;
mod models;
mod operations;
mod persistent_cli;
mod probe_cache;
mod probe_pool;
mod readiness;
mod replay;
mod requests;
mod session_server;
mod speed;
mod standby_pool;
mod state;
mod steering;
#[cfg(test)]
mod tests;
mod thread_rpc;
mod transcript;
mod turn;
mod usage;
mod usage_parse;
mod version;
mod vibe_events;
mod vibe_patch;

use std::convert::Infallible;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, FromRequest, Path, Request, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::stream;
use nacho_contracts::acp_remote::{
    AcpProtocol, AcpProxyAuthKeyReq, AcpProxyAuthRespondReq, AcpProxyAuthStartReq,
    AcpProxyAuthStatusReq, AcpProxyDeleteReq, AcpProxyInstallReq,
    AcpProxyIntegrationDisconnectReq, AcpProxyIntegrationKeyReq, AcpProxyIntegrationOAuthReq,
    AcpProxyIntegrationsListReq, AcpProxyModelsReq, AcpProxyTurnReq, AcpProxyUpdateReq,
    AcpProxyUsageLimitsReq, AcpProxyVersionsCheckReq,
};
use nacho_contracts::file_store::{MAX_INLINE_IMAGE_BYTES, MAX_INLINE_IMAGES};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot, watch};

use crate::state::ProxyState;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const PROXY_API: u32 = 20;
const BUILD_ID: &str = match option_env!("NACHO_ACP_BUILD_ID") {
    Some(value) => value,
    None => concat!("local-", env!("CARGO_PKG_VERSION")),
};
const SSE_KEEPALIVE_SECS: u64 = 15;
const MAX_TURN_BYTES: usize =
    2 * 1024 * 1024 + MAX_INLINE_IMAGES * (MAX_INLINE_IMAGE_BYTES as usize).div_ceil(3) * 4;
const OPERATION_IDLE_TIMEOUT: Duration = Duration::from_secs(3600);

struct CliArgs {
    bind: IpAddr,
    port: u16,
    token: Option<String>,
    idle_timeout_secs: u64,
    exit_on_idle: bool,
    allow_unauthenticated: bool,
}

fn env_bool(name: &str) -> bool {
    std::env::var(name)
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

fn parse_args() -> CliArgs {
    let mut bind = std::env::var("NACHO_ACP_BIND")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
    let mut port = std::env::var("NACHO_ACP_PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(7430_u16);
    let mut token = std::env::var("NACHO_ACP_TOKEN").ok();
    let mut idle_timeout_secs = std::env::var("NACHO_ACP_IDLE_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60_u64);
    let mut exit_on_idle = env_bool("NACHO_ACP_EXIT_ON_IDLE");
    let mut allow_unauthenticated = env_bool("NACHO_ACP_ALLOW_UNAUTHENTICATED");
    let mut iter = std::env::args().skip(1);
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--bind" => {
                if let Some(v) = iter.next().and_then(|s| s.parse().ok()) {
                    bind = v;
                }
            }
            "--port" => {
                if let Some(v) = iter.next().and_then(|s| s.parse().ok()) {
                    port = v;
                }
            }
            "--token" => token = iter.next(),
            "--idle-timeout" => {
                if let Some(v) = iter.next().and_then(|s| s.parse().ok()) {
                    idle_timeout_secs = v;
                }
            }
            "--exit-on-idle" => exit_on_idle = true,
            "--allow-unauthenticated" => allow_unauthenticated = true,
            _ => {}
        }
    }
    CliArgs {
        bind,
        port,
        token,
        idle_timeout_secs,
        exit_on_idle,
        allow_unauthenticated,
    }
}

pub(crate) fn validate_bind_auth(
    bind: IpAddr,
    token: Option<&str>,
    allow_unauthenticated: bool,
) -> Result<(), String> {
    let has_token = token.is_some_and(|t| !t.trim().is_empty());
    if !bind.is_loopback() && !has_token && !allow_unauthenticated {
        return Err(
            "refusing to bind non-loopback address without NACHO_ACP_TOKEN/--token (pass --allow-unauthenticated to override)"
                .to_owned(),
        );
    }
    Ok(())
}

pub(crate) fn router(state: ProxyState) -> Router {
    Router::new()
        .route("/v1/complete", post(complete::handle))
        .route(
            "/v1/turns/stream",
            post(submit_turn).layer(DefaultBodyLimit::max(MAX_TURN_BYTES)),
        )
        .route(
            "/v1/agent-sessions/stream",
            post(submit_turn).layer(DefaultBodyLimit::max(MAX_TURN_BYTES)),
        )
        .route("/v1/operations/{id}", get(operations::lookup))
        .route("/v1/operations/{id}/stream", get(operations::attach))
        .route(
            "/v1/sessions/{session_id}/steer",
            post(steering::submit).layer(DefaultBodyLimit::max(MAX_TURN_BYTES)),
        )
        .route("/v1/sessions/{session_id}/cancel", post(cancel_session))
        .route("/v1/sessions/{session_id}/stop", post(stop_session))
        .route("/v1/sessions/{session_id}/delete", post(delete_session))
        .route("/v1/auth/status", post(auth_status))
        .route("/v1/auth/start", post(auth_start))
        .route("/v1/auth/code/start", post(auth_start))
        .route("/v1/auth/{attempt_id}/poll", post(auth_poll))
        .route("/v1/auth/{attempt_id}/respond", post(auth_respond))
        .route("/v1/auth/{attempt_id}/cancel", post(auth_cancel))
        .route("/v1/auth/key", post(auth_set_key))
        .route("/v1/auth/logout", post(auth_logout))
        .route("/v1/install", post(install_harness))
        .route("/v1/versions/check", post(check_versions))
        .route("/v1/update", post(update_harness))
        .route("/v1/integrations/list", post(integrations_list))
        .route("/v1/integrations/connect/key", post(integrations_connect_key))
        .route(
            "/v1/integrations/connect/oauth",
            post(integrations_connect_oauth),
        )
        .route("/v1/integrations/disconnect", post(integrations_disconnect))
        .route("/v1/models", post(discover_models))
        .route("/v1/models/batch", post(batch::models_batch))
        .route("/v1/usage/limits", post(usage_limits))
        .route("/v1/usage/limits/batch", post(batch::usage_limits_batch))
        .route("/internal/mcp/{session_id}", post(forward_internal_mcp))
        .layer(axum::middleware::from_fn_with_state(state.clone(), drain::admit))
        .route("/health", get(health))
        .route("/v1/drain", post(drain::begin))
        .route("/v1/drain/abort", post(drain::abort))
        .with_state(state)
}

async fn health(State(state): State<ProxyState>, headers: HeaderMap, uri: Uri) -> Json<Value> {
    if !is_authorized(&state, &headers) {
        return Json(json!({ "ok": true, "auth_supported": true, "models_supported": true, "proxy_api": PROXY_API }));
    }
    let bins = uri.query().and_then(|q| {
        q.split('&')
            .filter_map(|pair| pair.split_once('='))
            .find(|(k, _)| *k == "bins")
            .map(|(_, v)| v)
    });
    Json(json!({
        "ok": true,
        "version": VERSION,
        "build_id": BUILD_ID,
        "instance_generation": state.instance_generation,
        "auth_supported": true,
        "models_supported": true,
        "proxy_api": PROXY_API,
        "operations_supported": true,
        "active_sessions": state.active_count().await,
        "detected_harnesses": state::detect_harnesses(bins),
    }))
}

async fn submit_turn(State(state): State<ProxyState>, request: Request) -> Response {
    if !is_authorized(&state, request.headers()) {
        return unauthorized();
    }
    match Json::from_request(request, &state).await {
        Ok(Json(submission)) => run_turn_stream(state, submission).await,
        Err(error) => error.into_response(),
    }
}

async fn run_turn_stream(state: ProxyState, submission: operations::Submission) -> Response {
    state.touch_global().await;
    let req = submission.request;
    if req.ephemeral {
        return complete::respond(&state, req).await;
    }
    let operation = if let Some(id) = submission.operation_id {
        match state.operations.access(id.clone(), Some(&req)).await {
            Ok(operations::Entry::New(sender)) => Some((id, sender)),
            Ok(entry) => return operations::replay(entry, submission.replay_events),
            Err(code) => return code.into_response(),
        }
    } else {
        None
    };
    let (tx, rx) = mpsc::unbounded_channel::<Value>();
    let (cancel_tx, cancel_rx) = oneshot::channel();
    let access = state.register_turn(&req, cancel_tx).await;
    let task_state = state.clone();
    tokio::spawn(async move {
        let reader = access.prepare(&task_state, &req.harness, false).await;
        let (frame_tx, frame_rx) = mpsc::unbounded_channel::<Value>();
        let (activity_tx, mut activity_rx) = watch::channel(0_u64);
        let relay = replay::Forwarder::new(operation.clone(), task_state.operations.clone(), &req);
        let forwarder = tokio::spawn(relay.run(frame_rx, activity_tx, tx.clone()));
        let run = async {
            reader.as_ref().map_err(Clone::clone)?;
            run_harness(&task_state, &req, &frame_tx, cancel_rx).await
        };
        let outcome = if operation.is_some() {
            run_operation_with_idle_timeout(run, &mut activity_rx, OPERATION_IDLE_TIMEOUT).await
        } else {
            run.await
        };
        drop(frame_tx);
        let draft = forwarder.await.unwrap_or_default();
        finish_turn(&task_state, &req, operation, draft.finish(outcome), &tx).await;
        drop(reader);
    });
    sse_response(rx)
}

async fn run_operation_with_idle_timeout(
    run: impl Future<Output = crate::turn::Outcome>,
    activity: &mut watch::Receiver<u64>,
    timeout: Duration,
) -> crate::turn::Outcome {
    let mut run = std::pin::pin!(run);
    loop {
        let idle = tokio::time::sleep_until(tokio::time::Instant::now() + timeout);
        tokio::pin!(idle);
        tokio::select! {
            biased;
            outcome = run.as_mut() => return outcome,
            changed = activity.changed() => {
                if changed.is_err() {
                    return run.await;
                }
            }
            _ = idle.as_mut() => {
                return Err(format!(
                    "Proxy operation idle timeout exceeded after {}s without activity",
                    timeout.as_secs()
                ));
            }
        }
    }
}

async fn finish_turn(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    operation: Option<(String, replay::Sender)>,
    outcome: turn::Outcome,
    tx: &mpsc::UnboundedSender<Value>,
) {
    let ext_id = state.external_id(&req.session_id).await;
    let mut final_frame = match outcome {
        Ok(reply) => reply.frame(),
        Err(message) if message == "turn cancelled" => {
            turn::Reply::from_reason(String::new(), "cancelled").frame()
        }
        Err(message) => json!({"type":"error", "message":message}),
    };
    final_frame["external_session_id"] = json!(ext_id);
    state.clear_turn(req).await;
    let frame = if let Some((id, sender)) = operation {
        final_frame["operation_id"] = json!(id);
        final_frame["turn_id"] = json!(req.turn_id);
        let frame = state.operations.finish(id, final_frame).await;
        sender.send_modify(|history| history.finish(frame.clone()));
        frame
    } else {
        final_frame
    };
    let _ = tx.send(frame);
}

async fn run_harness(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
    tx: &mpsc::UnboundedSender<Value>,
    cancel: oneshot::Receiver<()>,
) -> crate::turn::Outcome {
    if req.harness.launch.agent_only.is_some()
        && (req.ephemeral || req.harness.disable_default_tools || req.session_id.trim().is_empty())
    {
        return Err("Agent requires a session with native tools".into());
    }
    if !req.ephemeral
        && let Some(program) = &req.harness.launch.session_server_command
        && auth::binary_exists_with(program, &req.harness.launch.extra_path_dirs)
    {
        return session_server::run(state, req, tx, cancel, program).await;
    }
    match req.harness.protocol {
        AcpProtocol::AcpStdio => acp_stdio::run_acp_stdio(state, req, tx, cancel).await,
        AcpProtocol::CliJsonStream if !req.audio.is_empty() => {
            Err("Audio is not supported by this CLI".into())
        }
        AcpProtocol::CliJsonStream => cli_stream::run_cli_stream(state, req, tx, cancel).await,
        AcpProtocol::JsonRpcThreadStream => {
            thread_rpc::run_thread_rpc(state, req, tx, cancel).await
        }
    }
}

fn sse_response(rx: mpsc::UnboundedReceiver<Value>) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-cache")
        .body(sse_body_stream(rx))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn sse_body_stream(rx: mpsc::UnboundedReceiver<Value>) -> Body {
    let mut keepalive = tokio::time::interval(Duration::from_secs(SSE_KEEPALIVE_SECS));
    keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let sse_stream = stream::unfold((rx, keepalive, true), |(mut receiver, mut tick, first)| async move {
        if first {
            tick.tick().await;
        }
        tokio::select! {
            item = receiver.recv() => {
                let val = item?;
                let chunk = format!("data: {val}\n\n");
                Some((Ok::<Bytes, Infallible>(Bytes::from(chunk)), (receiver, tick, false)))
            }
            _ = tick.tick() => {
                Some((Ok::<Bytes, Infallible>(Bytes::from_static(b": keepalive\n\n")), (receiver, tick, false)))
            }
        }
    });
    Body::from_stream(sse_stream)
}

async fn cancel_session(
    State(state): State<ProxyState>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
) -> Response {
    if !is_authorized(&state, &headers) {
        return unauthorized();
    }
    let turn_id = match headers.get("x-nacho-turn-id") {
        Some(value) => match value.to_str().ok().and_then(|id| id.parse().ok()) {
            Some(id) => Some(id),
            None => return StatusCode::BAD_REQUEST.into_response(),
        },
        None => None,
    };
    let cancelled = state.cancel_session(&session_id, turn_id).await;
    Json(json!({ "ok": true, "cancelled": cancelled })).into_response()
}

async fn stop_session(
    State(state): State<ProxyState>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
) -> Response {
    if !is_authorized(&state, &headers) {
        return unauthorized();
    }
    let stopped = state.stop_session(&session_id).await.is_some();
    Json(json!({ "ok": true, "stopped": stopped })).into_response()
}

async fn delete_session(
    State(state): State<ProxyState>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
    Json(req): Json<AcpProxyDeleteReq>,
) -> Response {
    if !is_authorized(&state, &headers) {
        return unauthorized();
    }
    let (warm_proc, cached_ext) = match state.stop_session(&session_id).await {
        Some(rec) => (rec.warm_acp, rec.external_session_id),
        None => (None, None),
    };
    let ext_id = cached_ext.or(req.external_session_id);
    if let (Some(harness), Some(ext_id)) = (req.harness.as_ref(), ext_id.as_deref()) {
        let Ok(_guard) = readiness::ready_command(&state, harness).await else {
            return Json(json!({ "ok": true, "deleted": false })).into_response();
        };
        match harness.protocol {
            AcpProtocol::AcpStdio => acp_stdio::delete_acp_session(warm_proc, harness, ext_id).await,
            AcpProtocol::CliJsonStream | AcpProtocol::JsonRpcThreadStream => {
                cli_stream::delete_cli_session(harness, ext_id).await
            }
        }
    }
    Json(json!({ "ok": true, "deleted": ext_id.is_some() })).into_response()
}

async fn auth_status(
    State(state): State<ProxyState>,
    headers: HeaderMap,
    Json(req): Json<AcpProxyAuthStatusReq>,
) -> Response {
    if !is_authorized(&state, &headers) {
        return unauthorized();
    }
    state.touch_global().await;
    Json(auth::check_status(&state, &req).await).into_response()
}

async fn auth_start(
    State(state): State<ProxyState>,
    headers: HeaderMap,
    Json(req): Json<AcpProxyAuthStartReq>,
) -> Response {
    if !is_authorized(&state, &headers) {
        return unauthorized();
    }
    state.touch_global().await;
    match auth::start_auth(&state, req).await {
        Ok(attempt) => Json(attempt).into_response(),
        Err(message) => (StatusCode::BAD_REQUEST, Json(json!({ "error": message }))).into_response(),
    }
}

async fn auth_poll(
    State(state): State<ProxyState>,
    headers: HeaderMap,
    Path(attempt_id): Path<String>,
) -> Response {
    if !is_authorized(&state, &headers) {
        return unauthorized();
    }
    state.touch_global().await;
    match auth::poll_auth(&state, &attempt_id).await {
        Ok(attempt) => Json(attempt).into_response(),
        Err(message) => (StatusCode::NOT_FOUND, Json(json!({ "error": message }))).into_response(),
    }
}

async fn auth_respond(
    State(state): State<ProxyState>,
    headers: HeaderMap,
    Path(attempt_id): Path<String>,
    Json(req): Json<AcpProxyAuthRespondReq>,
) -> Response {
    if !is_authorized(&state, &headers) {
        return unauthorized();
    }
    state.touch_global().await;
    match auth::respond_auth(&state, &attempt_id, &req.response).await {
        Ok(attempt) => Json(attempt).into_response(),
        Err(message) => (StatusCode::BAD_REQUEST, Json(json!({ "error": message }))).into_response(),
    }
}

async fn auth_cancel(
    State(state): State<ProxyState>,
    headers: HeaderMap,
    Path(attempt_id): Path<String>,
) -> Response {
    if !is_authorized(&state, &headers) {
        return unauthorized();
    }
    let cancelled = auth::cancel_auth(&state, &attempt_id).await;
    Json(json!({ "ok": true, "cancelled": cancelled })).into_response()
}

async fn auth_set_key(
    State(state): State<ProxyState>,
    headers: HeaderMap,
    Json(req): Json<AcpProxyAuthKeyReq>,
) -> Response {
    if !is_authorized(&state, &headers) {
        return unauthorized();
    }
    state.touch_global().await;
    let _guard = match readiness::ready_command(&state, &req.harness).await {
        Ok(guard) => guard,
        Err(message) => return (StatusCode::BAD_REQUEST, Json(json!({ "error": message }))).into_response(),
    };
    match auth::set_auth_key(&req).await {
        Ok(status) => {
            state.evict_warm_for_harness(&req.harness.id).await;
            Json(status).into_response()
        }
        Err(message) => (StatusCode::BAD_REQUEST, Json(json!({ "error": message }))).into_response(),
    }
}

async fn auth_logout(
    State(state): State<ProxyState>,
    headers: HeaderMap,
    Json(req): Json<AcpProxyAuthStatusReq>,
) -> Response {
    if !is_authorized(&state, &headers) {
        return unauthorized();
    }
    state.touch_global().await;
    let _guard = match readiness::ready_command(&state, &req.harness).await {
        Ok(guard) => guard,
        Err(message) => return (StatusCode::BAD_REQUEST, Json(json!({ "error": message }))).into_response(),
    };
    match auth::logout_auth(&req).await {
        Ok(status) => {
            state.evict_warm_for_harness(&req.harness.id).await;
            Json(status).into_response()
        }
        Err(message) => (StatusCode::BAD_REQUEST, Json(json!({ "error": message }))).into_response(),
    }
}

async fn discover_models(
    State(state): State<ProxyState>,
    headers: HeaderMap,
    Json(req): Json<AcpProxyModelsReq>,
) -> Response {
    if !is_authorized(&state, &headers) {
        return unauthorized();
    }
    state.touch_global().await;
    match models::discover_models(&state, &req.harness, req.force).await {
        Ok(catalog) => Json(catalog).into_response(),
        Err(message) => (StatusCode::BAD_REQUEST, Json(json!({ "error": message }))).into_response(),
    }
}

async fn usage_limits(
    State(state): State<ProxyState>,
    headers: HeaderMap,
    Json(req): Json<AcpProxyUsageLimitsReq>,
) -> Response {
    if !is_authorized(&state, &headers) {
        return unauthorized();
    }
    state.touch_global().await;
    match usage::probe_usage_limits(&state, &req.harness, req.force).await {
        Ok(res) => Json(res).into_response(),
        Err(message) => (StatusCode::BAD_REQUEST, Json(json!({ "error": message }))).into_response(),
    }
}

async fn install_harness(
    State(state): State<ProxyState>,
    headers: HeaderMap,
    Json(req): Json<AcpProxyInstallReq>,
) -> Response {
    if !is_authorized(&state, &headers) {
        return unauthorized();
    }
    state.touch_global().await;
    match integrations::install_harness(&state, &req).await {
        Ok(res) => Json(res).into_response(),
        Err(error) => error.into_response(),
    }
}

async fn check_versions(
    State(state): State<ProxyState>,
    headers: HeaderMap,
    Json(req): Json<AcpProxyVersionsCheckReq>,
) -> Response {
    if !is_authorized(&state, &headers) {
        return unauthorized();
    }
    state.touch_global().await;
    Json(version::check_versions(&state, &req).await).into_response()
}

async fn update_harness(
    State(state): State<ProxyState>,
    headers: HeaderMap,
    Json(req): Json<AcpProxyUpdateReq>,
) -> Response {
    if !is_authorized(&state, &headers) {
        return unauthorized();
    }
    state.touch_global().await;
    match version::update_harness(&state, &req).await {
        Ok(res) => Json(res).into_response(),
        Err(error) => error.into_response(),
    }
}

async fn integrations_list(
    State(state): State<ProxyState>,
    headers: HeaderMap,
    Json(req): Json<AcpProxyIntegrationsListReq>,
) -> Response {
    if !is_authorized(&state, &headers) {
        return unauthorized();
    }
    state.touch_global().await;
    match integrations::list_integrations(&state, &req.harness).await {
        Ok(res) => Json(res).into_response(),
        Err(message) => (StatusCode::BAD_REQUEST, Json(json!({ "error": message }))).into_response(),
    }
}

async fn integrations_connect_key(
    State(state): State<ProxyState>,
    headers: HeaderMap,
    Json(req): Json<AcpProxyIntegrationKeyReq>,
) -> Response {
    if !is_authorized(&state, &headers) {
        return unauthorized();
    }
    state.touch_global().await;
    match integrations::connect_key(&state, &req).await {
        Ok(res) => Json(res).into_response(),
        Err(message) => (StatusCode::BAD_REQUEST, Json(json!({ "error": message }))).into_response(),
    }
}

async fn integrations_connect_oauth(
    State(state): State<ProxyState>,
    headers: HeaderMap,
    Json(req): Json<AcpProxyIntegrationOAuthReq>,
) -> Response {
    if !is_authorized(&state, &headers) {
        return unauthorized();
    }
    state.touch_global().await;
    match integrations::start_oauth(&state, &req).await {
        Ok(attempt) => Json(attempt).into_response(),
        Err(message) => (StatusCode::BAD_REQUEST, Json(json!({ "error": message }))).into_response(),
    }
}

async fn integrations_disconnect(
    State(state): State<ProxyState>,
    headers: HeaderMap,
    Json(req): Json<AcpProxyIntegrationDisconnectReq>,
) -> Response {
    if !is_authorized(&state, &headers) {
        return unauthorized();
    }
    state.touch_global().await;
    match integrations::disconnect_credential(&state, &req).await {
        Ok(res) => Json(res).into_response(),
        Err(message) => (StatusCode::BAD_REQUEST, Json(json!({ "error": message }))).into_response(),
    }
}

async fn forward_internal_mcp(
    State(state): State<ProxyState>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
    body: Bytes,
) -> Response {
    if !is_bearer_match(&headers, &state.internal_secret) {
        return unauthorized();
    }
    let Some(mcp) = state.active_mcp(&session_id).await else {
        return unauthorized();
    };
    let req = state
        .http_client
        .post(&mcp.url)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "application/json, text/event-stream")
        .header(header::AUTHORIZATION, format!("Bearer {}", mcp.token))
        .body(body);
    match req.send().await {
        Ok(resp) => {
            let status = StatusCode::from_u16(resp.status().as_u16())
                .unwrap_or(StatusCode::BAD_GATEWAY);
            let content_type = resp
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("application/json")
                .to_owned();
            let bytes = resp.bytes().await.unwrap_or_default();
            Response::builder()
                .status(status)
                .header(header::CONTENT_TYPE, content_type)
                .body(Body::from(bytes))
                .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response())
        }
        Err(err) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "error": format!("mcp upstream failed: {err}") })),
        )
            .into_response(),
    }
}

pub(crate) fn is_authorized(state: &ProxyState, headers: &HeaderMap) -> bool {
    let Some(expected) = state.token.as_deref() else {
        return true;
    };
    is_bearer_match(headers, expected)
}

fn is_bearer_match(headers: &HeaderMap, expected: &str) -> bool {
    let Some(provided) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
    else {
        return false;
    };
    constant_time_eq(provided.as_bytes(), expected.as_bytes())
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (a, b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({ "error": "unauthorized" })),
    )
        .into_response()
}

fn maybe_handle_info_flag() -> bool {
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--version" | "-V" => {
                println!("nacho-acp-proxy {VERSION} (proxy_api={PROXY_API}, build_id={BUILD_ID})");
                return true;
            }
            "--help" | "-h" => {
                println!(
                    "nacho-acp-proxy {VERSION} (proxy_api={PROXY_API}, build_id={BUILD_ID})\n\
                     Usage: nacho-acp-proxy [--bind ADDR] [--port PORT] [--token TOKEN] [--idle-timeout SECS] [--exit-on-idle] [--allow-unauthenticated] [--version] [--help]"
                );
                return true;
            }
            _ => {}
        }
    }
    false
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    if maybe_handle_info_flag() {
        return Ok(());
    }
    let args = parse_args();
    validate_bind_auth(args.bind, args.token.as_deref(), args.allow_unauthenticated)?;
    let state = ProxyState::try_new(args.token, args.idle_timeout_secs, args.exit_on_idle)?;
    state::sweep_stale_temp_files(state.idle_timeout);
    let reaper_state = state.clone();
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(30));
        loop {
            interval.tick().await;
            if reaper_state.reap_idle().await {
                let _ = shutdown_tx.send(());
                break;
            }
        }
    });
    let addr = SocketAddr::new(args.bind, args.port);
    let listener = tokio::net::TcpListener::bind(addr).await?;
    state.set_listen_port(listener.local_addr()?.port()).await;
    println!("nacho-acp-proxy listening on {}", listener.local_addr()?);
    let shutdown_state = state.clone();
    axum::serve(listener, router(state))
        .with_graceful_shutdown(drain::shutdown(shutdown_rx))
        .await?;
    shutdown_state.shutdown().await;
    Ok(())
}
