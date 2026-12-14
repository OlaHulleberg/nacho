use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use futures_util::future::join_all;
use nacho_contracts::acp_remote::{
    AcpProxyModelsBatchItem, AcpProxyModelsBatchReq, AcpProxyModelsBatchRes,
    AcpProxyUsageLimitsBatchItem, AcpProxyUsageLimitsBatchReq, AcpProxyUsageLimitsBatchRes,
};

use crate::state::ProxyState;

pub(crate) async fn usage_limits_batch(
    State(state): State<ProxyState>,
    headers: HeaderMap,
    Json(req): Json<AcpProxyUsageLimitsBatchReq>,
) -> Response {
    if !crate::is_authorized(&state, &headers) {
        return crate::unauthorized();
    }
    state.touch_global().await;
    Json(run_usage_limits_batch(&state, &req).await).into_response()
}

pub(crate) async fn run_usage_limits_batch(
    state: &ProxyState,
    req: &AcpProxyUsageLimitsBatchReq,
) -> AcpProxyUsageLimitsBatchRes {
    let futures = req.harnesses.iter().map(|item| {
        let force = req.force || item.force;
        async move {
            let harness_id = item.harness.id.clone();
            match crate::usage::probe_usage_limits(state, &item.harness, force).await {
                Ok(result) => AcpProxyUsageLimitsBatchItem {
                    harness_id,
                    result: Some(result),
                    error: None,
                },
                Err(error) => AcpProxyUsageLimitsBatchItem {
                    harness_id,
                    result: None,
                    error: Some(error),
                },
            }
        }
    });
    let items = join_all(futures).await;
    AcpProxyUsageLimitsBatchRes { items }
}

pub(crate) async fn models_batch(
    State(state): State<ProxyState>,
    headers: HeaderMap,
    Json(req): Json<AcpProxyModelsBatchReq>,
) -> Response {
    if !crate::is_authorized(&state, &headers) {
        return crate::unauthorized();
    }
    state.touch_global().await;
    Json(run_models_batch(&state, &req).await).into_response()
}

pub(crate) async fn run_models_batch(
    state: &ProxyState,
    req: &AcpProxyModelsBatchReq,
) -> AcpProxyModelsBatchRes {
    let futures = req.harnesses.iter().map(|item| {
        let force = req.force || item.force;
        async move {
            let harness_id = item.harness.id.clone();
            match crate::models::discover_models(state, &item.harness, force).await {
                Ok(result) => AcpProxyModelsBatchItem {
                    harness_id,
                    result: Some(result),
                    error: None,
                },
                Err(error) => AcpProxyModelsBatchItem {
                    harness_id,
                    result: None,
                    error: Some(error),
                },
            }
        }
    });
    let items = join_all(futures).await;
    AcpProxyModelsBatchRes { items }
}
