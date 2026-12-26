use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{Notify, oneshot};

use crate::state::{ActiveTurn, ProxyState};
use crate::turn::{Outcome, Reply};

pub const DRAIN: Duration = Duration::from_secs(3);

#[derive(Deserialize)]
pub struct PauseReq {
    #[serde(default = "default_grace")]
    grace_ms: u64,
    #[serde(default)]
    force: bool,
}

fn default_grace() -> u64 {
    20_000
}

#[derive(Deserialize)]
pub struct Request {
    turn_id: Option<Value>,
    #[serde(flatten)]
    pause: PauseReq,
}

pub async fn submit(
    State(state): State<ProxyState>,
    headers: HeaderMap,
    Path(session): Path<String>,
    Json(req): Json<Request>,
) -> Response {
    if !crate::is_authorized(&state, &headers) {
        return crate::unauthorized();
    }
    let id = req.turn_id.map(|id| match id {
        Value::String(s) => s,
        other => other.to_string(),
    });
    let paused = state
        .pause_session(&session, id.as_deref(), req.pause.grace_ms, req.pause.force)
        .await;
    Json(json!({"paused":paused})).into_response()
}

pub struct Guard(Arc<AtomicUsize>, Arc<Notify>);

impl Drop for Guard {
    fn drop(&mut self) {
        if self.0.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.1.notify_waiters();
        }
    }
}

impl ProxyState {
    pub async fn enter_mcp(&self, session: &str, tool: bool) -> Result<Option<Guard>, ()> {
        let sessions = self.sessions.lock().await;
        let Some(active) = sessions.get(session).and_then(|s| s.active_turn.as_ref()) else {
            return Ok(None);
        };
        if tool && active.pause_armed.load(Ordering::SeqCst) {
            return Err(());
        }
        active.in_flight_mcp.fetch_add(1, Ordering::SeqCst);
        Ok(Some(Guard(
            active.in_flight_mcp.clone(),
            active.mcp_idle.clone(),
        )))
    }

    pub async fn pause_session(
        &self,
        session_id: &str,
        turn_id: Option<&str>,
        grace_ms: u64,
        force: bool,
    ) -> bool {
        let mut sessions = self.sessions.lock().await;
        let Some(active) = sessions
            .get_mut(session_id)
            .and_then(|s| s.active_turn.as_mut())
        else {
            return false;
        };
        if turn_id.is_some_and(|id| id.parse().ok() != Some(active.turn_id)) {
            return false;
        }
        if active.pause_armed.load(Ordering::SeqCst) {
            return true;
        }
        if active.cancel_tx.is_none() {
            return false;
        }
        active.pause_armed.store(true, Ordering::SeqCst);
        active
            .pause_tx
            .take()
            .is_some_and(|tx| tx.send(PauseReq { grace_ms, force }).is_ok())
    }
}

pub struct Boundary {
    rx: oneshot::Receiver<PauseReq>,
    count: Arc<AtomicUsize>,
    idle: Arc<Notify>,
}

impl Boundary {
    pub fn new(active: &mut ActiveTurn) -> Self {
        let (tx, rx) = oneshot::channel();
        active.pause_tx = Some(tx);
        Self {
            rx,
            count: active.in_flight_mcp.clone(),
            idle: active.mcp_idle.clone(),
        }
    }

    async fn wait(self) -> Result<(), oneshot::error::RecvError> {
        let req = self.rx.await?;
        if !req.force && req.grace_ms > 0 {
            let settle = async {
                loop {
                    let notified = self.idle.notified();
                    tokio::pin!(notified);
                    notified.as_mut().enable();
                    if self.count.load(Ordering::SeqCst) == 0 {
                        break;
                    }
                    notified.await;
                }
                tokio::time::sleep(Duration::from_millis(150)).await;
            };
            let _ = tokio::time::timeout(Duration::from_millis(req.grace_ms), settle).await;
        }
        Ok(())
    }

    pub async fn run(
        self,
        state: &ProxyState,
        req: &nacho_contracts::acp_remote::AcpProxyTurnReq,
        run: impl Future<Output = Outcome>,
    ) -> Outcome {
        tokio::pin!(run);
        tokio::select! {
            result = &mut run => return result,
            Ok(()) = self.wait() => {}
        }
        if !state
            .cancel_session(&req.session_id, Some(req.turn_id))
            .await
        {
            return run.await;
        }
        let answer = run.await.unwrap_or_default().answer;
        Ok(
            Reply::stopped(answer, "paused_for_update", "Paused for runtime update")
                .with_retry(true),
        )
    }
}
