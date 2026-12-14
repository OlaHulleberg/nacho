use std::time::Duration;

use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use tokio::sync::oneshot;

use crate::state::ProxyState;

pub(crate) async fn admit(State(state): State<ProxyState>, req: Request, next: Next) -> Response {
    let Ok(_guard) = state.admission.try_read() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    next.run(req).await
}

pub(crate) async fn begin(State(state): State<ProxyState>, headers: HeaderMap) -> Response {
    if state.token.is_none() || !crate::is_authorized(&state, &headers) {
        return crate::unauthorized();
    }
    let mut task = state.drain_task.lock().await;
    let Ok(guard) = state.admission.clone().try_write_owned() else {
        return StatusCode::CONFLICT.into_response();
    };
    if state.busy().await {
        return StatusCode::CONFLICT.into_response();
    }
    state.standby_procs.evict_all().await;
    *task = Some(tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(60)).await;
        drop(guard);
    }));
    StatusCode::NO_CONTENT.into_response()
}

pub(crate) async fn abort(State(state): State<ProxyState>, headers: HeaderMap) -> Response {
    if state.token.is_none() || !crate::is_authorized(&state, &headers) {
        return crate::unauthorized();
    }
    if let Some(task) = state.drain_task.lock().await.take() {
        task.abort();
        let _ = task.await;
    }
    StatusCode::NO_CONTENT.into_response()
}

pub(crate) async fn shutdown(idle: oneshot::Receiver<()>) {
    #[cfg(unix)]
    if let Ok(mut term) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! {
            _ = term.recv() => {},
            _ = idle => {},
        }
        return;
    }
    let _ = idle.await;
}
