use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use nacho_contracts::acp_remote::{AcpMcpDelivery, AcpProxyTurnReq};
use nacho_contracts::llm::{CompleteRes, PermissionMode};
use serde_json::json;
use tokio::sync::{mpsc, oneshot};

use crate::state::ProxyState;

pub(crate) async fn handle(
    State(state): State<ProxyState>,
    headers: HeaderMap,
    Json(req): Json<AcpProxyTurnReq>,
) -> Response {
    if !crate::is_authorized(&state, &headers) {
        return crate::unauthorized();
    }
    state.touch_global().await;
    respond(&state, req).await
}

pub(crate) async fn respond(state: &ProxyState, mut req: AcpProxyTurnReq) -> Response {
    if req.harness.launch.agent_only.is_some() {
        return (StatusCode::BAD_REQUEST, Json(json!({"error":"Agent requires a session"}))).into_response();
    }
    let _guard = match crate::readiness::ready_command(state, &req.harness).await {
        Ok(guard) => guard,
        Err(error) => {
            return (StatusCode::BAD_GATEWAY, Json(json!({"error":error}))).into_response();
        }
    };
    req.ephemeral = true;
    req.fresh = true;
    req.external_session_id = None;
    req.images.clear();
    req.mcp = None;
    req.permission_mode = PermissionMode::Supervised;
    req.harness.disable_default_tools = true;
    let launch = &mut req.harness.launch;
    launch.base_args.append(&mut launch.ephemeral_args);
    if let AcpMcpDelivery::JsonFileFlag { strict_args, .. } = &launch.mcp_delivery {
        launch.base_args.extend_from_slice(strict_args);
    }
    let (tx, mut rx) = mpsc::unbounded_channel();
    let (_cancel, cancel_rx) = oneshot::channel();
    let run = crate::run_harness(state, &req, &tx, cancel_rx);
    match tokio::time::timeout(Duration::from_secs(40), run).await {
        Ok(Ok(reply)) => {
            let reason = match reply.stop {
                None => "stop".to_owned(),
                Some(stop) if matches!(stop.reason.as_str(), "failed" | "cancelled") => {
                    return (StatusCode::BAD_GATEWAY, Json(json!({"error":stop.message})))
                        .into_response();
                }
                Some(stop) => stop.reason,
            };
            Json(CompleteRes {
                content: reply.answer.trim().to_owned(),
                tool_calls: Vec::new(),
                finish_reason: reason,
                usage: crate::turn::usage(&mut rx),
            })
            .into_response()
        }
        Ok(Err(error)) => (StatusCode::BAD_GATEWAY, Json(json!({"error":error}))).into_response(),
        Err(_) => StatusCode::GATEWAY_TIMEOUT.into_response(),
    }
}

pub(crate) fn apply_env(cmd: &mut tokio::process::Command, req: &AcpProxyTurnReq) {
    if req.ephemeral {
        cmd.envs(&req.harness.launch.ephemeral_env)
            .env_remove("NACHO_MCP_TOKEN")
            .env_remove("NACHO_MCP_URL");
    }
}
