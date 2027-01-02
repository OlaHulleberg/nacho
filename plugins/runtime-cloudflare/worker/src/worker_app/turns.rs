use std::future::Future;

use worker::send::SendWrapper;

use super::*;
use futures_channel::mpsc::Receiver;
use futures_util::{StreamExt, stream};
use nacho_contracts::session::{
    CreateSessionReq, GetSessionReq, GetSessionRes, SessionKind, SessionMeta,
};
use nacho_contracts::tools::CancelTurnReq;
use stream_cf::SseChunk;

#[path = "intents.rs"]
mod intents;
struct Turn {
    session_id: String,
    root_id: String,
    method: &'static str,
    payload: Payload,
    fallback_title: Option<String>,
}

pub(crate) struct ScheduledTurn {
    pub session_id: String,
    pub method: &'static str,
    pub payload: Payload,
}

#[derive(Clone)]
pub(crate) struct TurnHost {
    alarms: SendWrapper<Arc<alarm::Owner>>,
    state: SendWrapper<Arc<State>>,
    env: Env,
    dynamic: Arc<crate::plugin_store::DynamicPlugins>,
    pub(super) hub: StreamHub,
    pub(super) queue: Arc<followup_queue::DoFollowUpStore>,
    pub(super) engine: Arc<nacho_durable_loop::DurableLoopNativePlugin>,
}

impl TurnHost {
    pub(crate) fn new(
        state: Arc<State>,
        env: Env,
        hub: StreamHub,
        alarms: Arc<alarm::Owner>,
        dynamic: Arc<crate::plugin_store::DynamicPlugins>,
    ) -> Self {
        let queue = Arc::new(followup_queue::DoFollowUpStore::new(
            state.storage(),
            hub.clone(),
        ));
        let engine = Arc::new(nacho_durable_loop::DurableLoopNativePlugin::with_store(
            queue.clone(),
        ));
        Self {
            queue,
            engine,
            alarms: SendWrapper::new(alarms),
            state: SendWrapper::new(state),
            env,
            dynamic,
            hub,
        }
    }

    pub(crate) fn state(&self) -> &State {
        self.state.0.as_ref()
    }

    pub(crate) fn sql(&self) -> SqlStorage {
        self.state().storage().sql()
    }

    pub(super) fn wait_until(&self, future: impl Future<Output = ()> + 'static) {
        self.state.wait_until(future);
    }
}

pub(crate) fn session_meta(sql: &SqlStorage, session_id: &str) -> Option<SessionMeta> {
    crate::storage_do::read_kv::<SessionMeta>(sql, "sessions", session_id)
        .ok()
        .flatten()
}

pub(crate) fn session_root(sql: &SqlStorage, session_id: &str) -> String {
    let mut current = session_id.to_owned();
    for _ in 0..16 {
        let Some(meta) = session_meta(sql, &current) else {
            break;
        };
        if !meta.is_subagent() {
            break;
        }
        let Some(parent) = meta
            .parent_session_id
            .filter(|parent| !parent.trim().is_empty() && *parent != current)
        else {
            break;
        };
        current = parent;
    }
    current
}

pub(super) async fn resolve_logical(
    kernel: &Kernel,
    path_id: &str,
    requested: &str,
) -> Result<String, KernelError> {
    let requested = requested.trim();
    if requested.is_empty() || requested == path_id {
        return Ok(path_id.to_owned());
    }
    let target = crate::mcp_route::McpTarget {
        root: path_id.to_owned(),
        child: Some(requested.to_owned()),
    };
    crate::mcp_route::resolve_mcp_session(kernel, &target)
        .await
        .map_err(|(_, message)| KernelError::plugin("invalid_session", message))
}

impl Turn {
    async fn read(
        kernel: &Kernel,
        req: &mut Request,
        path_id: &str,
        endpoint: &str,
    ) -> Result<Self, KernelError> {
        if endpoint.starts_with("resume") {
            let mut resume: ResumeReq = read_json(req).await?;
            let logical = resolve_logical(kernel, path_id, &resume.session_id).await?;
            resume.session_id = logical.clone();
            return Ok(Self {
                session_id: logical,
                root_id: path_id.to_owned(),
                method: "resume",
                payload: Payload::json(&resume)?,
                fallback_title: None,
            });
        }
        let mut turn: RunTurnReq = read_json(req).await?;
        let logical = resolve_logical(kernel, path_id, &turn.session_id).await?;
        turn.session_id = logical.clone();
        let title: String = turn
            .prompt
            .split_whitespace()
            .flat_map(|word| std::iter::once(' ').chain(word.chars()))
            .skip(1)
            .filter(|c| *c != '\0')
            .take(40)
            .collect();
        Ok(Self {
            session_id: logical,
            root_id: path_id.to_owned(),
            method: "run_turn",
            payload: Payload::json(&turn)?,
            fallback_title: Some(if title.is_empty() {
                "New Thread".into()
            } else {
                title
            }),
        })
    }
}

impl TurnHost {
    pub(crate) async fn start_turn(
        &self,
        kernel: &Kernel,
        session_id: &str,
        endpoint: &str,
        req: &mut Request,
    ) -> Result<Response, KernelError> {
        let turn = Turn::read(kernel, req, session_id, endpoint).await?;
        let sql = self.sql();
        let root_id = session_root(&sql, &turn.session_id);
        let seq = account::root_seq(sql.clone(), &turn.session_id)?;
        let Some(guard) = self
            .hub
            .try_begin_logical_turn(&turn.session_id, &root_id, seq)
        else {
            if endpoint == "turn/stream"
                && let Ok(request) = turn.payload.parse_json::<RunTurnReq>()
                && request.queue_if_busy
            {
                return self.queue_busy(request);
            }
            return json_response(&json!({"error":"turn_busy"}), 409);
        };
        self.persist(&turn.session_id, turn.method, &turn.payload, "queued_turn")
            .await?;
        let stream = if endpoint.ends_with("/stream") {
            let initial = self
                .queue
                .list(&turn.session_id)
                .ok()
                .map(|list| json!(list));
            let rx = self.hub.open_with_followups(&turn.session_id, initial);
            Some(sse_response(rx, None)?)
        } else {
            None
        };
        let (tx, rx) = oneshot::channel();
        let turn = Turn {
            root_id,
            ..turn
        };
        let kernel = kernel.clone();
        let host = self.clone();
        self.wait_until(async move {
            host.execute_turn(kernel, turn, guard, tx).await;
        });
        if let Some(response) = stream {
            return Ok(response);
        }
        payload_response(
            rx.await
                .map_err(|_| KernelError::plugin("worker", "turn cancelled"))??,
        )
    }

    pub(crate) async fn start_detached_turn(
        &self,
        kernel: &Kernel,
        session_id: &str,
        req: RunTurnReq,
    ) -> Result<(), KernelError> {
        let payload = Payload::json(&req)?;
        let sql = self.sql();
        let root_id = session_root(&sql, session_id);
        let seq = account::root_seq(sql.clone(), session_id)?;
        let guard = self
            .hub
            .try_begin_logical_turn(session_id, &root_id, seq)
            .ok_or_else(|| {
                KernelError::plugin(
                    "turn_busy",
                    "Another turn is already running on this thread.",
                )
            })?;
        self.persist(session_id, "run_turn", &payload, "queued_launch")
            .await?;
        ensure_session_meta(kernel, session_id, None).await;
        let meta = session_meta(&sql, session_id);
        let start = account::Publication {
            running: Some(true),
            kind: meta.as_ref().map(|item| item.kind),
            parent_session_id: meta.and_then(|item| item.parent_session_id),
            ..Default::default()
        };
        account::publish(self.env.clone(), sql, session_id.to_owned(), start).await;
        let turn = Turn {
            session_id: session_id.to_owned(),
            root_id,
            method: "run_turn",
            payload,
            fallback_title: None,
        };
        let (tx, _rx) = oneshot::channel();
        let kernel = kernel.clone();
        let host = self.clone();
        self.wait_until(async move {
            host.execute_turn(kernel, turn, guard, tx).await;
        });
        Ok(())
    }

    pub(crate) async fn run_logical_turn(
        &self,
        kernel: &Kernel,
        session_id: &str,
        method: &'static str,
        payload: Payload,
    ) -> Result<Payload, KernelError> {
        self.run_claimed(
            kernel,
            ScheduledTurn {
                session_id: session_id.to_owned(),
                method,
                payload,
            },
        )
        .await
    }

    pub(crate) async fn run_claimed(
        &self,
        kernel: &Kernel,
        scheduled: ScheduledTurn,
    ) -> Result<Payload, KernelError> {
        let ScheduledTurn {
            session_id,
            method,
            payload,
        } = scheduled;
        let sql = self.sql();
        let root_id = session_root(&sql, &session_id);
        let seq = account::root_seq(sql.clone(), &session_id)?;
        let guard = self
            .hub
            .try_begin_logical_turn(&session_id, &root_id, seq)
            .ok_or_else(|| {
                KernelError::plugin(
                    "turn_busy",
                    "Another turn is already running on this thread.",
                )
            })?;
        let turn = Turn {
            session_id,
            root_id,
            method,
            payload,
            fallback_title: None,
        };
        let (tx, rx) = oneshot::channel();
        let kernel = kernel.clone();
        let host = self.clone();
        self.persist(&turn.session_id, turn.method, &turn.payload, "queued_turn")
            .await?;
        host.execute_turn(kernel, turn, guard, tx).await;
        rx.await
            .map_err(|_| KernelError::plugin("worker", "turn cancelled"))?
    }

    async fn execute_turn(
        &self,
        kernel: Kernel,
        turn: Turn,
        guard: stream_cf::ActiveTurnGuard,
        notify: oneshot::Sender<Result<Payload, KernelError>>,
    ) {
        let Turn {
            session_id,
            root_id,
            method,
            payload,
            fallback_title,
        } = turn;
        ensure_session_meta(&kernel, &session_id, fallback_title.as_deref()).await;
        let sql = self.sql();
        let meta = session_meta(&sql, &session_id);
        let kind: Option<SessionKind> = meta.as_ref().map(|meta| meta.kind);
        let parent_session_id = meta
            .as_ref()
            .and_then(|meta| meta.parent_session_id.clone());
        let gate = match self.admission(&session_id, &root_id).await {
            Ok(Some(body)) => body,
            result => {
                let frame = json!({"type":"idle","paused_for_update":true,"detail":"Queued — waiting for runtime update…"});
                self.hub.finish_turn(&session_id, &frame);
                let _ = notify.send(result.and_then(|_| Payload::json(&frame)));
                return;
            }
        };
        let heartbeat = crate::busy::heartbeat(&self.env, meta, gate);
        self.dynamic.before_turn(&kernel).await;
        let start = account::Publication {
            running: Some(true),
            fallback_title,
            kind,
            parent_session_id: parent_session_id.clone(),
            ..Default::default()
        };
        let (_, (frame, output)) = futures_util::future::join(
            account::publish(self.env.clone(), sql.clone(), session_id.clone(), start),
            run_loop_frame(&kernel, method, payload),
        )
        .await;
        let paused = self.finish_intent(&session_id).unwrap_or(true);
        if let Err(err) = self.settle_queue(&session_id) {
            tracing::error!("follow-up settlement failed: {err}");
        }
        self.complete_frame(&session_id, &root_id, frame);
        drop(guard);
        drop(heartbeat);
        crate::busy::finish_turn(&self.env, &session_id).await;
        if !paused && (method != "run_followups" || output.is_ok()) && self.ready(&session_id) {
            self.start_followup_turn(kernel.clone(), session_id.clone());
        }
        let _ = notify.send(output);
        let still_running =
            self.hub.is_root_session(&session_id) || is_recovering_status(&sql, &session_id);
        let end = account::Publication {
            running: Some(still_running),
            kind,
            parent_session_id,
            ..Default::default()
        };
        account::publish(self.env.clone(), sql, session_id, end).await;
    }

    fn complete_frame(&self, id: &str, root: &str, frame: Value) {
        let sql = self.sql();
        let done = stream_cf::DoneMeta {
            seq: account::root_seq(sql.clone(), id).unwrap_or_default(),
            has_children: id == root && has_other_sessions(&sql, root),
        };
        self.hub.finish_turn_with_meta(id, frame, done);
    }
    pub(crate) async fn turn_status(
        &self,
        kernel: &Kernel,
        session_id: &str,
    ) -> Result<nacho_contracts::tools::TurnStatusRes, KernelError> {
        let req = TurnStatusReq {
            session_id: session_id.to_owned(),
        };
        let mut status = kernel
            .call_service(services::LOOP, "turn_status", Payload::json(&req)?)
            .await
            .ok()
            .and_then(|out| out.parse_json::<TurnStatusRes>().ok())
            .unwrap_or_else(|| TurnStatusRes {
                session_id: session_id.to_owned(),
                ..TurnStatusRes::default()
            });
        if status.running
            && !self.hub.is_root_session(session_id)
            && !is_recovering_status(&self.sql(), session_id)
        {
            clear_stale_loop_status(kernel, session_id).await;
            status.running = false;
            status.detail = None;
        } else if !status.running && self.hub.is_root_session(session_id) {
            status.running = true;
        }
        Ok(status)
    }

    pub(crate) async fn cancel_turn(
        &self,
        kernel: &Kernel,
        session_id: &str,
    ) -> Result<Value, KernelError> {
        let sql = self.sql();
        crate::approval_resume::remove_intent(&sql, session_id);
        self.stop_update(kernel, session_id).await?;
        let req = CancelTurnReq {
            session_id: session_id.to_owned(),
        };
        let payload = kernel
            .call_service(services::LOOP, "cancel_turn", Payload::json(&req)?)
            .await?;
        if !self.hub.is_root_session(session_id) {
            let meta = session_meta(&sql, session_id);
            let end = account::Publication {
                running: Some(false),
                kind: meta.as_ref().map(|item| item.kind),
                parent_session_id: meta.and_then(|item| item.parent_session_id),
                ..Default::default()
            };
            account::publish(self.env.clone(), sql, session_id.to_owned(), end).await;
        }
        Ok(payload.parse_json::<Value>().unwrap_or(Value::Null))
    }
}

pub(super) fn is_recovering_status(sql: &SqlStorage, session_id: &str) -> bool {
    crate::storage_do::read_kv::<Value>(sql, "loop_status", session_id)
        .ok()
        .flatten()
        .is_some_and(|status| {
            status["running"].as_bool() == Some(true)
                && status["recovery_attempt"].as_u64().is_some()
        })
}

async fn ensure_session_meta(kernel: &Kernel, session_id: &str, title: Option<&str>) {
    let lookup = GetSessionReq {
        id: session_id.to_owned(),
    };
    if let Ok(input) = Payload::json(&lookup)
        && let Ok(output) = kernel
            .call_service(nacho_contracts::services::SESSION, "get_session", input)
            .await
        && let Ok(result) = output.parse_json::<GetSessionRes>()
        && result.session.is_some()
    {
        return;
    }
    let create = CreateSessionReq {
        zone_id: None,
        id: session_id.to_owned(),
        title: title
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("New Thread")
            .to_owned(),
    };
    if let Ok(input) = Payload::json(&create) {
        let _ = kernel
            .call_service(nacho_contracts::services::SESSION, "create_session", input)
            .await;
    }
}

async fn run_loop_frame(
    kernel: &Kernel,
    method: &'static str,
    payload: Payload,
) -> (Value, Result<Payload, KernelError>) {
    crate::worker_app::hydrate_session_providers(kernel).await;
    let output = kernel.call_service(services::LOOP, method, payload).await;
    let frame = match &output {
        Ok(out) => match out.parse_json::<Value>() {
            Ok(val) => json!({ "type": "done", "turn": val }),
            Err(err) => json!({ "type": "error", "message": err.to_string() }),
        },
        Err(err) => json!({ "type": "error", "message": err.to_string() }),
    };
    (frame, output)
}

pub(super) fn sse_response(
    rx: Option<Receiver<SseChunk>>,
    idle: Option<nacho_contracts::agent::FollowUpListRes>,
) -> Result<Response, KernelError> {
    let mut response = match rx {
        Some(rx) => Response::from_stream(stream::unfold(rx, |mut rx| async move {
            let chunk = crate::deadline::within(SSE_KEEPALIVE_SECS * 1000, rx.next())
                .await
                .unwrap_or_else(|| Some(Ok(b": keepalive\n\n".to_vec())))?;
            Some((chunk, rx))
        })),
        None => {
            let mut bytes = Vec::new();
            if let Some(state) = idle {
                bytes = sse_frame(&json!({
                    "type":"followups","session_id":state.session_id,"state":state
                }));
            }
            bytes.extend(sse_frame(&json!({"type":"idle"})));
            Response::from_bytes(bytes)
        }
    }
    .map_err(worker_failure)?;
    let headers = response.headers_mut();
    headers
        .set("content-type", "text/event-stream; charset=utf-8")
        .map_err(worker_failure)?;
    headers
        .set("cache-control", "no-cache")
        .map_err(worker_failure)?;
    Ok(response)
}
