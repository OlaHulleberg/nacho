pub mod account;
pub mod pool;
pub mod turns;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use nacho_contracts::agent::{LoopPhase, TurnRes};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::{broadcast, mpsc, oneshot};

use self::account::AccountStore;
use self::pool::{PoolSpec, handle_pool_manage};
use self::turns::{TurnStore, sse_line};

pub const MOCK_WORKER_URL: &str = "https://nacho-host-cf.fixture.workers.dev";
pub const MOCK_REPO_URL: &str = "https://repo.fixture.nacho";

pub struct MockCloudInner {
    pub account: AccountStore,
    pub pool: PoolSpec,
    pub turns: TurnStore,
    pub event_gate: Option<oneshot::Receiver<()>>,
    turn_gate: Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>,
    pub repo_index: Option<Value>,
    pub repo_artifacts: BTreeMap<String, Vec<u8>>,
    pub requests: Vec<String>,
}

pub struct MockCloudServer {
    pub addr: SocketAddr,
    pub state: Arc<Mutex<MockCloudInner>>,
    pub ws_tx: broadcast::Sender<Value>,
}

#[derive(Clone)]
struct AppCtx {
    state: Arc<Mutex<MockCloudInner>>,
    ws_tx: broadcast::Sender<Value>,
}

impl MockCloudServer {
    pub async fn start() -> Result<Self, String> {
        let inner = MockCloudInner {
            account: AccountStore::default(),
            pool: PoolSpec::default(),
            turns: TurnStore::with_defaults(),
            event_gate: None,
            turn_gate: None,
            repo_index: None,
            repo_artifacts: BTreeMap::new(),
            requests: Vec::new(),
        };
        let state = Arc::new(Mutex::new(inner));
        let (ws_tx, _) = broadcast::channel(128);
        let ctx = AppCtx {
            state: Arc::clone(&state),
            ws_tx: ws_tx.clone(),
        };
        let app = build_router(ctx);
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| format!("bind mock cloud: {e}"))?;
        let addr = listener
            .local_addr()
            .map_err(|e| format!("local_addr mock cloud: {e}"))?;
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok(Self { addr, state, ws_tx })
    }

    pub fn http_base(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn ws_base(&self) -> String {
        format!("ws://{}", self.addr)
    }

    pub fn set_pool_delay_ms(&self, ms: u64) {
        if let Ok(mut guard) = self.state.lock() {
            guard.pool.delay_ms = ms;
        }
    }

    pub fn hold_next_turn(&self) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (started, ready) = oneshot::channel();
        let (resume, release) = oneshot::channel();
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.turn_gate = Some((started, release));
        (ready, resume)
    }

    pub fn set_turn_chunk_delay_ms(&self, ms: u64) {
        if let Ok(mut guard) = self.state.lock() {
            guard.turns.chunk_delay_ms = ms;
        }
    }

    pub fn set_r2_challenge(&self, key: String, proof: Value) {
        if let Ok(mut guard) = self.state.lock() {
            guard.account.challenges.insert(key, proof);
        }
    }

    pub fn completions(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pool
            .completions
    }

    pub fn pool_calls(&self) -> usize {
        self.state
            .lock()
            .map_or(0, |guard| guard.pool.call_count)
    }

    pub fn workspace_uploads(&self) -> Vec<(String, Value)> {
        self.state
            .lock()
            .map_or_else(|_| Vec::new(), |guard| guard.turns.workspace_uploads.clone())
    }
}

fn build_router(ctx: AppCtx) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/sync/enroll", post(sync_enroll))
        .route("/sync/changes", get(sync_changes))
        .route("/sync/push", post(sync_push))
        .route("/sync/devices", get(sync_devices))
        .route("/sync/devices/revoke", post(sync_revoke_device))
        .route("/sync/search", get(sync_search))
        .route("/sync/watch", get(sync_watch))
        .route("/pool/projection", get(pool_projection))
        .route("/pool/manage", post(pool_manage))
        .route("/sessions/{id}/turn/stream", post(post_turn_stream).get(get_turn_stream))
        .route("/sessions/{id}/resume/stream", post(post_turn_stream))
        .route("/sessions/{id}/events", get(session_events))
        .route("/sessions/{id}/turn/status", get(session_turn_status))
        .route("/sessions/{id}/compute/status", get(session_compute_status))
        .route("/sessions/{id}/workspace/manifest", post(session_workspace_manifest))
        .route("/repo/index.json", get(repo_index))
        .route("/repo/artifacts/{name}", get(repo_artifact))
        .route("/mock/models.json", get(mock_models_catalog))
        .with_state(ctx)
}

fn bearer_token(headers: &HeaderMap) -> &str {
    headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or_default()
}

fn verify(state: &Arc<Mutex<MockCloudInner>>, headers: &HeaderMap, path: &str) -> Result<String, (StatusCode, Json<Value>)> {
    let token = bearer_token(headers);
    let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
    guard.requests.push(path.to_owned());
    guard
        .account
        .verify_token(token)
        .ok_or_else(|| (StatusCode::UNAUTHORIZED, Json(json!({"error":"unauthorized"}))))
}

async fn health(State(ctx): State<AppCtx>) -> Json<Value> {
    if let Ok(mut guard) = ctx.state.lock() {
        guard.requests.push("/health".to_owned());
    }
    Json(json!({
        "ok": true,
        "worker_api": 6,
        "version": "0.1.99-e2e",
        "build_id": "e2e-build",
        "capabilities": [
            "account_sync_v1",
            "account_watch_v1",
            "turn_watch_v1",
            "pool_revisions_v1",
            "boat_inventory_v1"
        ]
    }))
}

async fn sync_enroll(State(ctx): State<AppCtx>, Json(body): Json<Value>) -> Response {
    let res = {
        let mut guard = ctx.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.requests.push("/sync/enroll".to_owned());
        guard.account.enroll(&body)
    };
    match res {
        Ok(val) => (StatusCode::OK, Json(val)).into_response(),
        Err((code, msg)) => {
            let status = StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_REQUEST);
            (status, Json(json!({ "error": msg }))).into_response()
        }
    }
}

fn query_param(uri: &Uri, key: &str) -> Option<String> {
    let query = uri.query()?;
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if k == key {
            return Some(v.to_owned());
        }
    }
    None
}

async fn sync_changes(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let dev = match verify(&ctx.state, &headers, "/sync/changes") {
        Ok(id) => id,
        Err(resp) => return resp.into_response(),
    };
    let after_rev = query_param(&uri, "after_rev")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let val = {
        let mut guard = ctx.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.account.changes(after_rev, &dev)
    };
    (StatusCode::OK, Json(val)).into_response()
}

async fn sync_push(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let dev = match verify(&ctx.state, &headers, "/sync/push") {
        Ok(id) => id,
        Err(resp) => return resp.into_response(),
    };
    let result = {
        let mut guard = ctx.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.account.push(&body, &dev)
    };
    match result {
        Ok((val, changed)) => {
            if changed {
                let _ = ctx.ws_tx.send(json!({ "type": "changed", "rev": val["rev"] }));
            }
            (StatusCode::OK, Json(val)).into_response()
        }
        Err((code, msg)) => {
            let status = StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_REQUEST);
            (status, Json(json!({ "error": msg }))).into_response()
        }
    }
}

async fn sync_devices(State(ctx): State<AppCtx>, headers: HeaderMap) -> Response {
    let dev = match verify(&ctx.state, &headers, "/sync/devices") {
        Ok(id) => id,
        Err(resp) => return resp.into_response(),
    };
    let val = ctx
        .state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .account
        .list_devices(&dev);
    (StatusCode::OK, Json(val)).into_response()
}

async fn sync_revoke_device(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = verify(&ctx.state, &headers, "/sync/devices/revoke") {
        return resp.into_response();
    }
    let id = body["device_id"].as_str().unwrap_or_default();
    let val = ctx
        .state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .account
        .revoke_device(id);
    (StatusCode::OK, Json(val)).into_response()
}

async fn sync_search(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    if let Err(resp) = verify(&ctx.state, &headers, "/sync/search") {
        return resp.into_response();
    }
    let q = query_param(&uri, "q").unwrap_or_default();
    let val = ctx
        .state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .account
        .search_threads(&q);
    (StatusCode::OK, Json(val)).into_response()
}

async fn sync_watch(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if let Err(resp) = verify(&ctx.state, &headers, "/sync/watch") {
        return resp.into_response();
    }
    ws.on_upgrade(move |socket| handle_ws_watch(socket, ctx))
}

async fn handle_ws_watch(socket: WebSocket, ctx: AppCtx) {
    let (mut sink, mut stream) = socket.split();
    let hello = {
        let guard = ctx.state.lock().unwrap_or_else(|e| e.into_inner());
        let active: Vec<String> = guard.account.active_sessions.iter().cloned().collect();
        json!({ "type": "hello", "rev": guard.account.rev, "active_sessions": active })
    };
    if sink.send(Message::Text(hello.to_string().into())).await.is_err() {
        return;
    }
    let mut rx = ctx.ws_tx.subscribe();
    loop {
        tokio::select! {
            frame = rx.recv() => {
                let Ok(value) = frame else { break };
                if sink.send(Message::Text(value.to_string().into())).await.is_err() {
                    break;
                }
            }
            incoming = stream.next() => {
                if matches!(incoming, None | Some(Ok(Message::Close(_))) | Some(Err(_))) {
                    break;
                }
            }
        }
    }
}

async fn pool_projection(State(ctx): State<AppCtx>, headers: HeaderMap) -> Response {
    if let Err(resp) = verify(&ctx.state, &headers, "/pool/projection") {
        return resp.into_response();
    }
    let rev = ctx.state.lock().unwrap_or_else(|e| e.into_inner()).pool.revision;
    (StatusCode::OK, Json(json!({ "revision": rev }))).into_response()
}

async fn pool_manage(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = verify(&ctx.state, &headers, "/pool/manage") {
        return resp.into_response();
    }
    let delay = ctx.state.lock().unwrap_or_else(|e| e.into_inner()).pool.delay_ms;
    if delay > 0 {
        tokio::time::sleep(Duration::from_millis(delay)).await;
    }
    let (val, rev) = {
        let mut guard = ctx.state.lock().unwrap_or_else(|e| e.into_inner());
        let val = handle_pool_manage(&mut guard.pool, &body);
        (val, guard.pool.revision)
    };
    let body_bytes = serde_json::to_vec(&val).unwrap_or_default();
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-pool-revision", rev.to_string())
        .body(Body::from(body_bytes))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn post_turn_stream(
    State(ctx): State<AppCtx>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = verify(&ctx.state, &headers, "/sessions/turn/stream") {
        return resp.into_response();
    }
    let prompt = body["user_input"]
        .as_str()
        .or_else(|| body["prompt"].as_str())
        .unwrap_or("Hello");
    let (user_ev, chunks, delay_ms, live_tx, start_rev) = {
        let mut guard = ctx.state.lock().unwrap_or_else(|e| e.into_inner());
        let ev = guard.turns.append_event(
            &session_id,
            "user_message",
            json!({ "role": "user", "content": prompt }),
        );
        let seq = ev["seq"].as_u64().unwrap_or(1);
        let title: String = prompt.chars().take(48).collect();
        guard.account.upsert_thread_from_turn(&session_id, &title, seq);
        let rev = guard.account.set_session_active(&session_id, true);
        let tx = guard.turns.begin_live(&session_id, seq);
        let chunks = guard.turns.reply_chunks.clone();
        let delay = guard.turns.chunk_delay_ms;
        (ev, chunks, delay, tx, rev)
    };
    let _ = ctx.ws_tx.send(json!({
        "type": "changed",
        "rev": start_rev,
        "session_id": session_id,
        "running": true,
    }));
    let (out_tx, out_rx) = mpsc::channel::<Result<String, std::io::Error>>(32);
    let task = MockTurnTask {
        ctx: ctx.clone(),
        session_id,
        user_ev,
        chunks,
        delay_ms,
        live_tx,
        out_tx,
    };
    tokio::spawn(run_mock_turn_stream(task));
    sse_response(out_rx)
}

struct MockTurnTask {
    ctx: AppCtx,
    session_id: String,
    user_ev: Value,
    chunks: Vec<String>,
    delay_ms: u64,
    live_tx: broadcast::Sender<Value>,
    out_tx: mpsc::Sender<Result<String, std::io::Error>>,
}

async fn run_mock_turn_stream(task: MockTurnTask) {
    let ev_frame = json!({ "type": "event", "event": task.user_ev });
    let _ = task.out_tx.send(Ok(sse_line(&ev_frame))).await;
    let _ = task.live_tx.send(ev_frame);
    let gate = task.ctx.state.lock().unwrap_or_else(|e| e.into_inner()).turn_gate.take();
    if let Some((started, release)) = gate {
        let _ = started.send(());
        let _ = release.await;
    }
    let mut full = String::new();
    for chunk in &task.chunks {
        if task.delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(task.delay_ms)).await;
        }
        full.push_str(chunk);
        if let Ok(mut guard) = task.ctx.state.lock() {
            guard.turns.append_draft(&task.session_id, chunk);
        }
        let frame = json!({ "type": "delta", "session_id": task.session_id, "delta": chunk });
        let _ = task.out_tx.send(Ok(sse_line(&frame))).await;
        let _ = task.live_tx.send(frame);
    }
    finish_mock_turn(task, full).await;
}

async fn finish_mock_turn(task: MockTurnTask, full: String) {
    let (assistant_ev, end_rev) = {
        let mut guard = task.ctx.state.lock().unwrap_or_else(|e| e.into_inner());
        let ev = guard.turns.append_event(
            &task.session_id,
            "assistant_message",
            json!({ "role": "assistant", "content": full }),
        );
        let seq = ev["seq"].as_u64().unwrap_or(2);
        guard.account.upsert_thread_from_turn(&task.session_id, "Thread", seq);
        let rev = guard.account.set_session_active(&task.session_id, false);
        guard.turns.finish_live(&task.session_id);
        (ev, rev)
    };
    let asst_frame = json!({ "type": "event", "event": assistant_ev });
    let _ = task.out_tx.send(Ok(sse_line(&asst_frame))).await;
    let _ = task.live_tx.send(asst_frame);
    let seq = assistant_ev["seq"].as_u64().unwrap_or(2);
    let turn = TurnRes {
        stop: None,
        session_id: task.session_id.clone(),
        turn_id: 1,
        step: 1,
        phase: LoopPhase::Completed { answer: full },
        steps_executed: 1,
    };
    let done = json!({
        "type": "done",
        "seq": seq,
        "has_children": false,
        "turn": turn,
    });
    let _ = task.out_tx.send(Ok(sse_line(&done))).await;
    let _ = task.live_tx.send(done);
    let _ = task.ctx.ws_tx.send(json!({
        "type": "changed",
        "rev": end_rev,
        "session_id": task.session_id,
        "running": false,
    }));
}

async fn get_turn_stream(
    State(ctx): State<AppCtx>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = verify(&ctx.state, &headers, "/sessions/turn/stream:watch") {
        return resp.into_response();
    }
    let sub = {
        let guard = ctx.state.lock().unwrap_or_else(|e| e.into_inner());
        let last = guard.turns.last_seq(&session_id);
        (last, guard.turns.subscribe_live(&session_id))
    };
    let (out_tx, out_rx) = mpsc::channel::<Result<String, std::io::Error>>(32);
    tokio::spawn(async move {
        let (last_seq, live) = sub;
        let Some((seq, draft, mut rx)) = live else {
            let idle = json!({ "type": "idle", "seq": last_seq });
            let _ = out_tx.send(Ok(sse_line(&idle))).await;
            return;
        };
        let snap = json!({
            "type": "snapshot",
            "seq": seq,
            "status": { "session_id": session_id, "running": true, "step": 1 },
            "drafts": { &session_id: draft },
            "exec_drafts": {},
        });
        let _ = out_tx.send(Ok(sse_line(&snap))).await;
        while let Ok(frame) = rx.recv().await {
            let is_terminal = matches!(frame["type"].as_str(), Some("done" | "error" | "idle"));
            if out_tx.send(Ok(sse_line(&frame))).await.is_err() || is_terminal {
                break;
            }
        }
    });
    sse_response(out_rx)
}

fn sse_response(rx: mpsc::Receiver<Result<String, std::io::Error>>) -> Response {
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-cache")
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn session_events(
    State(ctx): State<AppCtx>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    if let Err(resp) = verify(&ctx.state, &headers, "/sessions/events") {
        return resp.into_response();
    }
    let gate = {
        let mut state = ctx.state.lock().unwrap_or_else(|e| e.into_inner());
        state.requests.push(uri.to_string());
        state.event_gate.take()
    };
    if let Some(gate) = gate {
        let _ = gate.await;
    }
    let after_seq = query_param(&uri, "after_seq")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let limit = query_param(&uri, "limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(256);
    let state = ctx.state.lock().unwrap_or_else(|e| e.into_inner());
    let val =
        if let Some(before) = query_param(&uri, "before_seq").and_then(|s| s.parse::<u64>().ok()) {
            let events = state
                .turns
                .events
                .get(&session_id)
                .map(Vec::as_slice)
                .unwrap_or_default();
            let end = events.partition_point(|e| e["seq"].as_u64().unwrap_or_default() < before);
            let start = end.saturating_sub(limit);
            let children = state
                .account
                .threads
                .values()
                .filter(|row| row["parent_session_id"] == session_id)
                .map(|row| {
                    let mut meta = row.clone();
                    meta["id"] = row["session_id"].clone();
                    meta
                })
                .collect::<Vec<_>>();
            json!({"events":&events[start..end],"has_more":start>0,"children":children})
        } else {
            state.turns.events_after(&session_id, after_seq, limit)
        };
    (StatusCode::OK, Json(val)).into_response()
}

async fn session_turn_status(
    State(ctx): State<AppCtx>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = verify(&ctx.state, &headers, "/sessions/turn/status") {
        return resp.into_response();
    }
    let running = ctx
        .state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .account
        .active_sessions
        .contains(&session_id);
    (
        StatusCode::OK,
        Json(json!({ "session_id": session_id, "running": running, "step": if running { 1 } else { 0 } })),
    )
        .into_response()
}

async fn session_compute_status(
    State(ctx): State<AppCtx>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = verify(&ctx.state, &headers, "/sessions/compute/status") {
        return resp.into_response();
    }
    (
        StatusCode::OK,
        Json(json!({
            "session_id": session_id,
            "runtime_id": "cloudflare",
            "state": "ready",
            "tier": "sandbox",
            "can_sleep": true,
            "can_pull_changes": false,
        })),
    )
        .into_response()
}

async fn session_workspace_manifest(
    State(ctx): State<AppCtx>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = verify(&ctx.state, &headers, "/sessions/workspace/manifest") {
        return resp.into_response();
    }
    ctx.state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .turns
        .workspace_uploads
        .push((session_id, body));
    (StatusCode::OK, Json(json!({ "ok": true, "missing": [] }))).into_response()
}

async fn repo_index(State(ctx): State<AppCtx>) -> Response {
    let val = ctx
        .state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .repo_index
        .clone()
        .unwrap_or_else(|| json!({ "schema_version": 1, "plugins": [] }));
    (StatusCode::OK, Json(val)).into_response()
}

async fn repo_artifact(State(ctx): State<AppCtx>, Path(name): Path<String>) -> Response {
    let bytes = ctx
        .state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .repo_artifacts
        .get(&name)
        .cloned();
    match bytes {
        Some(data) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/wasm")
            .body(Body::from(data))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn mock_models_catalog() -> Json<Value> {
    Json(json!({}))
}
