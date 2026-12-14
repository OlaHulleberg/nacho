use std::collections::BTreeMap;
use std::error::Error;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use nacho_contracts::acp_remote::{AcpHostEndpoint, EnsureAcpEndpointReq};
use nacho_contracts::exec::{ExecBackendHint, ExecRequest};
use nacho_contracts::runtime::{ComputeState, ComputeStatus};
use nacho_contracts::sandbox::{SandboxExecReq, SandboxExecRes, SandboxSessionReq};
use nacho_contracts::services;
use nacho_contracts::storage::{KvGetReq, KvGetRes, KvPutReq};
use nacho_host_local::boot_full_kernel;
use nacho_kernel::{Kernel, Payload};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::net::TcpListener;

const ACP_BOAT_SERVICE: &str = "service.acp_host.boat";
const SANDBOX_BOAT_SERVICE: &str = "service.sandbox.boat";

#[derive(Clone, Copy, PartialEq, Eq)]
enum ArchivingResumePolicy {
    Conflict,
    AbortStop,
}

#[derive(Clone)]
struct MockBoatConfig {
    ready_polls: usize,
    archiving_polls: usize,
    archiving_resume: ArchivingResumePolicy,
    max_grant_ms: Option<u64>,
    long_cmd_delay_ms: u64,
    health_delay_ms: u64,
    manifest_delay_ms: u64,
    fail_patch_after: Option<usize>,
    fail_patch_expired: bool,
    initial_probe_outdated: bool,
}

impl Default for MockBoatConfig {
    fn default() -> Self {
        Self {
            ready_polls: 2,
            archiving_polls: 0,
            archiving_resume: ArchivingResumePolicy::Conflict,
            max_grant_ms: Some(700),
            long_cmd_delay_ms: 1_500,
            health_delay_ms: 0,
            manifest_delay_ms: 0,
            fail_patch_after: None,
            fail_patch_expired: false,
            initial_probe_outdated: true,
        }
    }
}

#[derive(Clone)]
struct MockSandbox {
    labels: Value,
    id: String,
    state: String,
    machine_type: String,
    archive_after: SystemTime,
    ready_polls_left: usize,
    archiving_polls_left: usize,
    proxy_started: bool,
}

#[derive(Default)]
struct MockBoatTelemetry {
    saved: Vec<Value>,
    snapshots: Vec<Value>,
    deleted: Vec<String>,
    old_saves: usize,
    pin_on_recheck: Option<(usize, String)>,
    disk: Option<std::path::PathBuf>,
    create_keys: Vec<String>,
    org_headers: Vec<String>,
    list_offsets: Vec<usize>,
    fail_list_at: Option<usize>,
    lose_create: bool,
    next_get_status: Option<StatusCode>,
    create_bodies: Vec<Value>,
    patch_bodies: Vec<(String, Value)>,
    label_patch_status: Option<StatusCode>,
    resume_calls: usize,
    legacy_extend_calls: usize,
    get_polls: usize,
    host_calls: usize,
    health_calls: usize,
    manifest_calls: usize,
    commands_seen: Vec<String>,
    route_generation: Option<String>,
    not_ready_rejections: usize,
    archived_mid_command: bool,
}

struct MockBoatState {
    addr: SocketAddr,
    cfg: Mutex<MockBoatConfig>,
    sandboxes: Mutex<BTreeMap<String, MockSandbox>>,
    next_id: Mutex<usize>,
    telemetry: Mutex<MockBoatTelemetry>,
}

impl MockBoatState {
    fn lock_cfg(&self) -> std::sync::MutexGuard<'_, MockBoatConfig> {
        self.cfg.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lock_sandboxes(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, MockSandbox>> {
        self.sandboxes.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lock_telemetry(&self) -> std::sync::MutexGuard<'_, MockBoatTelemetry> {
        self.telemetry.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn next_sandbox_id(&self) -> String {
        let mut seq = self.next_id.lock().unwrap_or_else(|e| e.into_inner());
        *seq += 1;
        format!("bx_e2e_{}", *seq)
    }

    fn grant_deadline(&self, requested_secs: u64) -> SystemTime {
        let req_ms = requested_secs.saturating_mul(1_000).max(1);
        let cap_ms = self.lock_cfg().max_grant_ms;
        let effective_ms = cap_ms.map_or(req_ms, |cap| req_ms.min(cap));
        SystemTime::now() + Duration::from_millis(effective_ms)
    }

    fn seed_ready_sandbox(&self, id: &str, machine_type: &str, ttl_ms: u64) {
        let deadline = SystemTime::now() + Duration::from_millis(ttl_ms);
        self.lock_sandboxes().insert(
            id.to_owned(),
            MockSandbox {
                labels: Value::Null,
                id: id.to_owned(),
                state: "ready".to_owned(),
                machine_type: machine_type.to_owned(),
                archive_after: deadline,
                ready_polls_left: 0,
                archiving_polls_left: 0,
                proxy_started: true,
            },
        );
    }
}

fn refresh_archive_state(sb: &mut MockSandbox) {
    if sb.state == "ready" && SystemTime::now() >= sb.archive_after {
        sb.state = "archived".to_owned();
    }
}

fn sandbox_json(sb: &MockSandbox) -> Value {
    json!({
        "ok": true,
        "sandbox": {
            "labels": sb.labels,
            "id": sb.id,
            "state": sb.state,
            "type": sb.machine_type,
            "updatedAt": "2026-01-01T00:00:00Z",
            "snapshotAvailable":false,
            "archiveAfter": (sb.state!="stopped").then(||format_iso_utc(sb.archive_after)),
        }
    })
}

async fn handle_create(
    State(state): State<Arc<MockBoatState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    {
        let mut tel = state.lock_telemetry();
        tel.create_bodies.push(body.clone());
        tel.create_keys.push(
            headers["idempotency-key"]
                .to_str()
                .unwrap_or_default()
                .to_owned(),
        );
        if let Some(org) = headers.get("x-boat-org") {
            tel.org_headers
                .push(org.to_str().unwrap_or_default().to_owned());
        }
    }
    if let Some(name) = body["from"].as_str()
        && !state
            .lock_telemetry()
            .saved
            .iter()
            .any(|s| s["name"] == name && s["status"] == "ready")
    {
        return (StatusCode::NOT_FOUND, Json(Value::Null));
    }
    let id = state.next_sandbox_id();
    let machine_type = body
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("small")
        .to_owned();
    let ttl_secs = body.get("ttlSeconds").and_then(Value::as_u64).unwrap_or(60);
    let cfg = state.lock_cfg().clone();
    let initial_state = if cfg.ready_polls > 0 {
        "provisioning"
    } else {
        "ready"
    };
    let sb = MockSandbox {
        labels: body["labels"].clone(),
        id: id.clone(),
        state: initial_state.to_owned(),
        machine_type,
        archive_after: state.grant_deadline(ttl_secs),
        ready_polls_left: cfg.ready_polls,
        archiving_polls_left: 0,
        proxy_started: !cfg.initial_probe_outdated,
    };
    let out = sandbox_json(&sb);
    state.lock_sandboxes().insert(id, sb);
    if std::mem::take(&mut state.lock_telemetry().lose_create) {
        return (StatusCode::BAD_GATEWAY, Json(json!({"ok":false})));
    }
    (StatusCode::OK, Json(out))
}

async fn handle_list(
    State(state): State<Arc<MockBoatState>>,
    uri: axum::http::Uri,
) -> (StatusCode, Json<Value>) {
    let offset = match uri.query() {
        None => 0,
        Some(cursor) => {
            let Some(index) = cursor
                .strip_prefix("cursor=next%20%2B%26%3D")
                .and_then(|n| n.parse().ok())
            else {
                return (StatusCode::BAD_REQUEST, Json(Value::Null));
            };
            index
        }
    };
    {
        let mut tel = state.lock_telemetry();
        tel.list_offsets.push(offset);
        if tel.fail_list_at == Some(offset) {
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"ok":false})));
        }
    }
    let mut map = state.lock_sandboxes();
    let mut list = Vec::new();
    if let Some(sb) = map.values_mut().nth(offset) {
        refresh_archive_state(sb);
        list.push(sandbox_json(sb)["sandbox"].clone());
    }
    let next = (offset + 1 < map.len()).then(|| format!("next +&={}", offset + 1));
    (
        StatusCode::OK,
        Json(json!({"ok":true,"sandboxes":list,
        "pageInfo":{"hasMore":next.is_some(),"nextCursor":next}})),
    )
}

async fn handle_get(
    State(state): State<Arc<MockBoatState>>,
    Path(id): Path<String>,
) -> (StatusCode, Json<Value>) {
    if let Some(status) = state.lock_telemetry().next_get_status.take() {
        return (status, Json(Value::Null));
    }
    state.lock_telemetry().get_polls += 1;
    let mut map = state.lock_sandboxes();
    let Some(sb) = map.get_mut(&id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "message": "sandbox not found" })),
        );
    };
    if sb.state == "archiving" {
        if sb.archiving_polls_left > 1 {
            sb.archiving_polls_left -= 1;
        } else {
            sb.archiving_polls_left = 0;
            sb.state = "archived".to_owned();
        }
    } else if sb.state == "provisioning" {
        if sb.ready_polls_left > 1 {
            sb.ready_polls_left -= 1;
        } else {
            sb.ready_polls_left = 0;
            sb.state = "ready".to_owned();
        }
    }
    refresh_archive_state(sb);
    (StatusCode::OK, Json(sandbox_json(sb)))
}

fn patch_labels(state: &MockBoatState, id: &str, body: Value) -> (StatusCode, Json<Value>) {
    if let Some(status) = state.lock_telemetry().label_patch_status {
        return (status, Json(json!({"message":"unsupported labels"})));
    }
    let mut map = state.lock_sandboxes();
    let Some(sb) = map.get_mut(id) else {
        return (StatusCode::NOT_FOUND, Json(Value::Null));
    };
    sb.labels = body["labels"].clone();
    (StatusCode::OK, Json(sandbox_json(sb)))
}

async fn handle_patch(
    State(state): State<Arc<MockBoatState>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let extend_only = body.get("extendOnly").and_then(Value::as_bool);
    let ttl_secs = body.get("ttlSeconds").and_then(Value::as_u64);
    let patch_count = {
        let mut tel = state.lock_telemetry();
        tel.patch_bodies.push((id.clone(), body.clone()));
        tel.patch_bodies.len()
    };
    if body["labels"].is_object() {
        return patch_labels(&state, &id, body);
    }
    if extend_only != Some(true) || ttl_secs.is_none_or(|v| v == 0) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "message": "ttlSeconds and extendOnly: true required" })),
        );
    }
    let cfg = state.lock_cfg().clone();
    if cfg
        .fail_patch_after
        .is_some_and(|limit| patch_count > limit)
    {
        if cfg.fail_patch_expired {
            return (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "sandbox": { "id": id, "state": "ready", "archiveAfter": "2020-01-01T00:00:00Z" }
                })),
            );
        }
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "message": "simulated renewal error" })),
        );
    }
    let next_deadline = state.grant_deadline(ttl_secs.unwrap_or(60));
    let mut map = state.lock_sandboxes();
    let Some(sb) = map.get_mut(&id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "message": "sandbox not found" })),
        );
    };
    refresh_archive_state(sb);
    if sb.state != "ready" && sb.state != "provisioning" {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "ok": false, "message": "cannot extend archived sandbox" })),
        );
    }
    if next_deadline > sb.archive_after {
        sb.archive_after = next_deadline;
    }
    (StatusCode::OK, Json(sandbox_json(sb)))
}

async fn handle_legacy_extend(
    State(state): State<Arc<MockBoatState>>,
) -> (StatusCode, Json<Value>) {
    state.lock_telemetry().legacy_extend_calls += 1;
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "ok": false, "message": "legacy /extend endpoint is not supported" })),
    )
}

async fn handle_resume(
    State(state): State<Arc<MockBoatState>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    state.lock_telemetry().resume_calls += 1;
    let ttl_secs = body.get("ttlSeconds").and_then(Value::as_u64).unwrap_or(60);
    let next_deadline = state.grant_deadline(ttl_secs);
    let ready_polls = state.lock_cfg().ready_polls;
    let mut map = state.lock_sandboxes();
    let Some(sb) = map.get_mut(&id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "message": "sandbox not found" })),
        );
    };
    let archiving_resume = state.lock_cfg().archiving_resume;
    if matches!(sb.state.as_str(), "archiving" | "stopping")
        && archiving_resume == ArchivingResumePolicy::Conflict
    {
        state.lock_telemetry().not_ready_rejections += 1;
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "ok": false,
                "code": "sandbox_stopping",
                "message": "sandbox is archiving"
            })),
        );
    }
    sb.archiving_polls_left = 0;
    sb.state = if ready_polls > 0 {
        "provisioning".to_owned()
    } else {
        "ready".to_owned()
    };
    sb.ready_polls_left = ready_polls;
    sb.archive_after = next_deadline;
    (StatusCode::OK, Json(sandbox_json(sb)))
}

async fn handle_stop(
    State(state): State<Arc<MockBoatState>>,
    Path(id): Path<String>,
) -> (StatusCode, Json<Value>) {
    let archiving_polls = state.lock_cfg().archiving_polls;
    if let Some(sb) = state.lock_sandboxes().get_mut(&id) {
        if archiving_polls > 0 {
            sb.state = "archiving".to_owned();
            sb.archiving_polls_left = archiving_polls;
            return (StatusCode::ACCEPTED, Json(sandbox_json(sb)));
        }
        sb.state = "stopped".to_owned();
    }
    (StatusCode::OK, Json(json!({ "ok": true })))
}

async fn handle_put_file(
    State(state): State<Arc<MockBoatState>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let mut map = state.lock_sandboxes();
    let Some(sb) = map.get_mut(&id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "message": "sandbox not found" })),
        );
    };
    refresh_archive_state(sb);
    if sb.state != "ready" {
        state.lock_telemetry().not_ready_rejections += 1;
        return (
            StatusCode::CONFLICT,
            Json(json!({ "ok": false, "message": "sandbox not ready for file write" })),
        );
    }
    if let Some(disk) = &state.lock_telemetry().disk
        && workspace::stage(disk, &body).is_err()
    {
        return (StatusCode::BAD_REQUEST, Json(Value::Null));
    }
    (StatusCode::OK, Json(json!({ "ok": true })))
}

async fn handle_host(
    State(state): State<Arc<MockBoatState>>,
    Path(id): Path<String>,
) -> (StatusCode, Json<Value>) {
    state.lock_telemetry().host_calls += 1;
    let mut map = state.lock_sandboxes();
    let Some(sb) = map.get_mut(&id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "message": "sandbox not found" })),
        );
    };
    refresh_archive_state(sb);
    if sb.state != "ready" {
        state.lock_telemetry().not_ready_rejections += 1;
        return (
            StatusCode::CONFLICT,
            Json(json!({ "ok": false, "message": "sandbox not ready for host" })),
        );
    }
    let url = format!("http://{}/proxy/{id}", state.addr);
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "url": url, "isProtected": false })),
    )
}

fn proxy_identity() -> Value {
    json!({"ok": true, "proxy_api": 16, "version": "0.1.1",
        "build_id": release::BUILD_ID, "instance_generation": "boot1"})
}

async fn handle_proxy_health(
    State(state): State<Arc<MockBoatState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> (StatusCode, Json<Value>) {
    state.lock_telemetry().health_calls += 1;
    if !headers
        .get("authorization")
        .is_some_and(|v| v.as_bytes().starts_with(b"Bearer nacp_"))
    {
        return (StatusCode::OK, Json(json!({"ok": true, "proxy_api": 16})));
    }
    let delay_ms = state.lock_cfg().health_delay_ms;
    if delay_ms > 0 {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(delay_ms);
        while tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(30)).await;
            let mut map = state.lock_sandboxes();
            if let Some(sb) = map.get_mut(&id) {
                refresh_archive_state(sb);
                if sb.state != "ready" {
                    state.lock_telemetry().archived_mid_command = true;
                    return (
                        StatusCode::SERVICE_UNAVAILABLE,
                        Json(json!({ "ok": false })),
                    );
                }
            }
        }
    }
    let mut map = state.lock_sandboxes();
    let Some(sb) = map.get_mut(&id) else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "ok": false })),
        );
    };
    refresh_archive_state(sb);
    if sb.state != "ready" || !sb.proxy_started {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "ok": false })),
        );
    }
    let mut identity = proxy_identity();
    if let Some(generation) = &state.lock_telemetry().route_generation {
        identity["instance_generation"] = json!(generation);
    }
    (StatusCode::OK, Json(identity))
}

async fn handle_command(
    State(state): State<Arc<MockBoatState>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let cmd = body
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if let Some(spec) = body["env"]["NACHO_ACP_DEPLOY"].as_str() {
        state.lock_telemetry().commands_seen.push(spec.to_owned());
    }
    state.lock_telemetry().commands_seen.push(cmd.clone());
    if let Some(err) = check_ready_for_command(&state, &id) {
        return err;
    }
    if let Some(disk) = &state.lock_telemetry().disk {
        return workspace::execute(disk, &cmd);
    }
    let is_long = cmd.contains("NACHO_ACP_DEPLOY") || cmd.contains("LONG_WORK");
    if is_long && let Some(err) = run_long_command_with_archive_check(&state, &id).await {
        return err;
    }
    let stdout = evaluate_command_stdout(&state, &id, &cmd);
    let now_iso = format_iso_utc(SystemTime::now());
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "exitCode": 0,
            "stdout": stdout,
            "stderr": "",
            "timedOut": false,
            "startedAt": now_iso,
            "finishedAt": now_iso,
        })),
    )
}

fn check_ready_for_command(state: &MockBoatState, id: &str) -> Option<(StatusCode, Json<Value>)> {
    let mut map = state.lock_sandboxes();
    let Some(sb) = map.get_mut(id) else {
        return Some((
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "message": "sandbox not found" })),
        ));
    };
    refresh_archive_state(sb);
    if sb.state != "ready" {
        state.lock_telemetry().not_ready_rejections += 1;
        return Some((
            StatusCode::CONFLICT,
            Json(json!({ "ok": false, "message": "sandbox not ready" })),
        ));
    }
    None
}

async fn run_long_command_with_archive_check(
    state: &MockBoatState,
    id: &str,
) -> Option<(StatusCode, Json<Value>)> {
    let delay_ms = state.lock_cfg().long_cmd_delay_ms;
    let deadline = tokio::time::Instant::now() + Duration::from_millis(delay_ms);
    while tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(30)).await;
        let mut map = state.lock_sandboxes();
        let Some(sb) = map.get_mut(id) else {
            return Some((
                StatusCode::NOT_FOUND,
                Json(json!({ "ok": false, "message": "sandbox vanished" })),
            ));
        };
        refresh_archive_state(sb);
        if sb.state != "ready" {
            state.lock_telemetry().archived_mid_command = true;
            return Some((
                StatusCode::CONFLICT,
                Json(json!({ "ok": false, "message": "sandbox archived mid-command" })),
            ));
        }
    }
    None
}

fn evaluate_command_stdout(state: &MockBoatState, id: &str, cmd: &str) -> String {
    let mut map = state.lock_sandboxes();
    let Some(sb) = map.get_mut(id) else {
        return String::new();
    };
    if cmd.contains("NACHO_ACP_DEPLOY") {
        sb.proxy_started = true;
        return proxy_identity().to_string();
    }
    "workspace-ok\n".to_owned()
}

async fn start_mock_boat_server(cfg: MockBoatConfig) -> Result<Arc<MockBoatState>, Box<dyn Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let state = Arc::new(MockBoatState {
        addr,
        cfg: Mutex::new(cfg),
        sandboxes: Mutex::new(BTreeMap::new()),
        next_id: Mutex::new(0),
        telemetry: Mutex::new(MockBoatTelemetry::default()),
    });
    let app = lifecycle::routes()
        .route("/manifest.json", get(release::manifest))
        .route("/sandboxes", post(handle_create).get(handle_list))
        .route(
            "/sandboxes/{id}",
            get(handle_get)
                .patch(handle_patch)
                .delete(lifecycle::delete),
        )
        .route("/sandboxes/{id}/extend", post(handle_legacy_extend))
        .route("/sandboxes/{id}/resume", post(handle_resume))
        .route("/sandboxes/{id}/stop", post(handle_stop))
        .route("/sandboxes/{id}/commands", post(handle_command))
        .route("/sandboxes/{id}/files", put(handle_put_file))
        .route("/sandboxes/{id}/host", post(handle_host))
        .route("/proxy/{id}/health", get(handle_proxy_health))
        .with_state(Arc::clone(&state));
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok(state)
}

async fn call_json<Req: Serialize, Res: DeserializeOwned>(
    kernel: &Kernel,
    service: &str,
    method: &str,
    req: &Req,
) -> Result<Res, Box<dyn Error>> {
    let out = kernel
        .call_service(service, method, Payload::json(req)?)
        .await?;
    Ok(out.parse_json()?)
}

async fn kv_put(
    kernel: &Kernel,
    namespace: &str,
    key: &str,
    value: Value,
) -> Result<(), Box<dyn Error>> {
    let _: Value = call_json(
        kernel,
        services::STORAGE,
        "kv_put",
        &KvPutReq {
            namespace: namespace.to_owned(),
            key: key.to_owned(),
            value,
        },
    )
    .await?;
    Ok(())
}

async fn patch_acp_vm_state(
    kernel: &Kernel,
    field: &str,
    value: Value,
) -> Result<(), Box<dyn Error>> {
    let res: KvGetRes = call_json(
        kernel,
        services::STORAGE,
        "kv_get",
        &KvGetReq {
            namespace: "acp_host_boat".to_owned(),
            key: "vm_state".to_owned(),
        },
    )
    .await?;
    let mut state = res.value.ok_or("missing acp_host_boat vm_state")?;
    state[field] = value;
    kv_put(kernel, "acp_host_boat", "vm_state", state).await
}

fn format_iso_utc(time: SystemTime) -> String {
    let dur = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let total_secs = dur.as_secs();
    let millis = dur.subsec_millis();
    let days = (total_secs / 86_400) as i64;
    let rem = total_secs % 86_400;
    let hour = rem / 3_600;
    let min = (rem % 3_600) / 60;
    let sec = rem % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}.{millis:03}Z")
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (y + i64::from(m <= 2), m as u32, d as u32)
}

fn build_long_exec_req(session_id: &str) -> SandboxExecReq {
    SandboxExecReq {
        exec: ExecRequest {
            session_id: session_id.to_owned(),
            code: "LONG_WORK".to_owned(),
            language: "shell".to_owned(),
            workspace_files: BTreeMap::from([("hello.txt".to_owned(), "world".to_owned())]),
            backend: ExecBackendHint::Container,
            compute_tier: None,
            timeout_ms: 30_000,
            hydration: None,
        },
        cwd: String::new(),
        env_vars: BTreeMap::new(),
        pending_deletes: Vec::new(),
        synced_hashes: BTreeMap::new(),
        now_ms: None,
    }
}

async fn seed_idle_boat_plugins(
    kernel: &Kernel,
    server: &MockBoatState,
    ttl_ms: u64,
) -> Result<(), Box<dyn Error>> {
    let config = json!({"api_key":"boat_e2e_key","api_base":format!("http://{}",server.addr)});
    kv_put(kernel, "acp_host_boat", "config", config.clone()).await?;
    kv_put(kernel, "sandbox_boat", "config", config).await?;
    let _ = claims::ensure(kernel, "idle").await?;
    let _: SandboxExecRes = call_json(
        kernel,
        SANDBOX_BOAT_SERVICE,
        "exec",
        &build_long_exec_req("e2e-idle-sess"),
    )
    .await?;
    let archive_at = SystemTime::now() + Duration::from_millis(ttl_ms);
    for sb in server.lock_sandboxes().values_mut() {
        sb.archive_after = archive_at;
    }
    let archive_ms = archive_at
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    patch_acp_vm_state(kernel, "archive_after_ms", json!(archive_ms)).await?;
    *server.lock_telemetry() = MockBoatTelemetry::default();
    Ok(())
}

#[tokio::test]
async fn acp_host_boat_real_http_long_install_renews_shorter_grants_and_surfaces_errors()
-> Result<(), Box<dyn Error>> {
    let server = start_mock_boat_server(MockBoatConfig::default()).await?;
    let kernel = release::boot(&server, None).await?;
    kv_put(
        &kernel,
        "acp_host_boat",
        "config",
        json!({
            "api_key": "boat_e2e_key",
            "api_base": format!("http://{}", server.addr),
            "lease_active_ttl_secs": 2,
            "lease_renew_interval_ms": 500,
            "ready_poll_interval_ms": 25,
            "ready_timeout_ms": 2000
        }),
    )
    .await?;
    let ep: AcpHostEndpoint = call_json(
        &kernel,
        ACP_BOAT_SERVICE,
        "ensure_endpoint",
        &EnsureAcpEndpointReq {
            session_id: "e2e-acp-install".to_owned(),
            idle_timeout_secs: 60,
            force_refresh: false,
        },
    )
    .await?;
    assert!(ep.endpoint_url.contains("/proxy/bx_e2e_1"));
    assert_long_op_telemetry(&server, true);
    server.lock_cfg().fail_patch_after = Some(0);
    let fail_res = kernel
        .call_service(
            ACP_BOAT_SERVICE,
            "ensure_endpoint",
            Payload::json(&EnsureAcpEndpointReq {
                session_id: "e2e-acp-err".to_owned(),
                idle_timeout_secs: 60,
                force_refresh: true,
            })?,
        )
        .await;
    assert!(fail_res.is_err());
    Ok(())
}

fn assert_long_op_telemetry(server: &MockBoatState, expect_idle_flag: bool) {
    let tel = server.lock_telemetry();
    assert_eq!(tel.legacy_extend_calls, 0);
    assert_eq!(tel.not_ready_rejections, 0);
    assert!(!tel.archived_mid_command);
    assert!(tel.get_polls >= 2);
    assert!(tel.patch_bodies.len() >= 3);
    assert!(tel.patch_bodies.iter().all(|(_, b)| {
        b.get("extendOnly") == Some(&json!(true)) && b.get("ttlSeconds") == Some(&json!(2))
    }));
    if expect_idle_flag {
        assert!(tel.commands_seen.iter().any(|c| c.contains(r#""idle":360"#)));
    }
}

#[tokio::test]
async fn acp_host_rejects_misdirected_route_and_rechecks_cached_generation()
-> Result<(), Box<dyn Error>> {
    let server = start_mock_boat_server(MockBoatConfig {
        ready_polls: 0,
        max_grant_ms: None,
        long_cmd_delay_ms: 0,
        ..MockBoatConfig::default()
    })
    .await?;
    let kernel = release::boot(&server, None).await?;
    kv_put(
        &kernel,
        "acp_host_boat",
        "config",
        json!({"api_key": "boat_e2e_key", "api_base": format!("http://{}", server.addr)}),
    )
    .await?;
    let request = EnsureAcpEndpointReq {
        session_id: "route-test".to_owned(),
        idle_timeout_secs: 60,
        force_refresh: false,
    };
    let ensure =
        || call_json::<_, AcpHostEndpoint>(&kernel, ACP_BOAT_SERVICE, "ensure_endpoint", &request);
    server.lock_telemetry().route_generation = Some("different-process".to_owned());
    assert!(ensure().await.is_err());
    server.lock_telemetry().route_generation = None;
    let endpoint = ensure().await?;
    let commands = server.lock_telemetry().commands_seen.len();
    assert_eq!(endpoint.endpoint_url, ensure().await?.endpoint_url);
    assert_eq!(commands, server.lock_telemetry().commands_seen.len());
    patch_acp_vm_state(&kernel, "verified_at_ms", json!(1)).await?;
    server.lock_telemetry().route_generation = Some("different-process".to_owned());
    assert!(ensure().await.is_err());
    Ok(())
}

#[tokio::test]
async fn acp_host_boat_real_http_default_policy_grants_300s_with_60s_idle_setting()
-> Result<(), Box<dyn Error>> {
    let server = start_mock_boat_server(MockBoatConfig {
        ready_polls: 0,
        max_grant_ms: None,
        long_cmd_delay_ms: 0,
        initial_probe_outdated: false,
        ..MockBoatConfig::default()
    })
    .await?;
    let kernel = release::boot(&server, None).await?;
    kv_put(
        &kernel,
        "acp_host_boat",
        "config",
        json!({
            "api_key": "boat_e2e_key",
            "api_base": format!("http://{}", server.addr),
            "ready_poll_interval_ms": 20
        }),
    )
    .await?;
    let _: AcpHostEndpoint = call_json(
        &kernel,
        ACP_BOAT_SERVICE,
        "ensure_endpoint",
        &EnsureAcpEndpointReq {
            session_id: "e2e-acp-default".to_owned(),
            idle_timeout_secs: 60,
            force_refresh: false,
        },
    )
    .await?;
    let tel = server.lock_telemetry();
    assert_eq!(tel.create_bodies.len(), 1);
    assert_eq!(tel.create_bodies[0]["ttlSeconds"], json!(300));
    assert_eq!(tel.legacy_extend_calls, 0);
    Ok(())
}

#[tokio::test]
async fn sandbox_boat_real_http_long_command_waits_ready_renews_lease_and_surfaces_errors()
-> Result<(), Box<dyn Error>> {
    let server = start_mock_boat_server(MockBoatConfig {
        ready_polls: 2,
        max_grant_ms: Some(700),
        long_cmd_delay_ms: 1_500,
        initial_probe_outdated: false,
        ..MockBoatConfig::default()
    })
    .await?;
    let (kernel, _) = boot_full_kernel(None).await?;
    kv_put(
        &kernel,
        "sandbox_boat",
        "config",
        json!({
            "api_key": "boat_e2e_key",
            "api_base": format!("http://{}", server.addr),
            "machine_type": "small",
            "ttl_seconds": 60,
            "lease_active_ttl_secs": 2,
            "lease_renew_interval_ms": 500,
            "ready_poll_interval_ms": 25,
            "ready_timeout_ms": 2000
        }),
    )
    .await?;
    let req = build_long_exec_req("e2e-sb-long");
    let res: SandboxExecRes = call_json(&kernel, SANDBOX_BOAT_SERVICE, "exec", &req).await?;
    assert_eq!(res.result.exit_code, 0);
    assert_eq!(res.result.stdout, "workspace-ok\n");
    assert_long_op_telemetry(&server, false);
    server.lock_cfg().fail_patch_after = Some(0);
    let err_res = kernel
        .call_service(SANDBOX_BOAT_SERVICE, "exec", Payload::json(&req)?)
        .await;
    assert!(err_res.is_err());
    Ok(())
}

#[tokio::test]
async fn passive_peek_and_status_polling_allow_both_boat_vms_to_sleep_naturally()
-> Result<(), Box<dyn Error>> {
    let server = claims::fast_server().await?;
    let kernel = release::boot(&server, None).await?;
    let ttl_ms = 600;
    seed_idle_boat_plugins(&kernel, &server, ttl_ms).await?;
    let first_peek: Value =
        call_json(&kernel, ACP_BOAT_SERVICE, "peek_endpoint", &Value::Null).await?;
    assert!(!first_peek.is_null());
    let sess_req = SandboxSessionReq {
        session_id: "e2e-idle-sess".to_owned(),
    };
    let first_status: ComputeStatus =
        call_json(&kernel, SANDBOX_BOAT_SERVICE, "status", &sess_req).await?;
    assert_eq!(first_status.state, ComputeState::Awake);
    let (mut saw_acp_sleep, mut saw_ws_sleep) = (false, false);
    let poll_interval_ms = 50;
    for _ in 0..(2 * ttl_ms / poll_interval_ms) {
        tokio::time::sleep(Duration::from_millis(poll_interval_ms)).await;
        let peek: Value =
            call_json(&kernel, ACP_BOAT_SERVICE, "peek_endpoint", &Value::Null).await?;
        let st: ComputeStatus =
            call_json(&kernel, SANDBOX_BOAT_SERVICE, "status", &sess_req).await?;
        saw_acp_sleep |= peek.is_null();
        saw_ws_sleep |= st.state == ComputeState::Sleeping;
        if saw_acp_sleep && saw_ws_sleep {
            break;
        }
    }
    assert!(saw_acp_sleep && saw_ws_sleep);
    let tel = server.lock_telemetry();
    assert!(tel.patch_bodies.is_empty());
    assert_eq!(tel.resume_calls, 0);
    assert!(tel.create_bodies.is_empty());
    assert_eq!(tel.legacy_extend_calls, 0);
    Ok(())
}

#[tokio::test]
async fn mid_flight_expired_renewal_surfaces_error_during_long_command()
-> Result<(), Box<dyn Error>> {
    let server = start_mock_boat_server(MockBoatConfig {
        ready_polls: 0,
        max_grant_ms: Some(500),
        long_cmd_delay_ms: 1_500,
        fail_patch_after: Some(1),
        fail_patch_expired: true,
        initial_probe_outdated: false,
        ..MockBoatConfig::default()
    })
    .await?;
    let (kernel, _) = boot_full_kernel(None).await?;
    kv_put(
        &kernel,
        "sandbox_boat",
        "config",
        json!({
            "api_key": "boat_e2e_key",
            "api_base": format!("http://{}", server.addr),
            "machine_type": "small",
            "ttl_seconds": 60,
            "lease_active_ttl_secs": 2,
            "lease_renew_interval_ms": 300,
            "ready_poll_interval_ms": 20,
            "ready_timeout_ms": 2000
        }),
    )
    .await?;
    let req = build_long_exec_req("e2e-sb-mid-fail");
    let err = kernel
        .call_service(SANDBOX_BOAT_SERVICE, "exec", Payload::json(&req)?)
        .await
        .err()
        .ok_or("expected mid-flight renewal failure")?;
    assert!(err.to_string().contains("expired"));
    assert!(server.lock_telemetry().patch_bodies.len() >= 2);
    Ok(())
}

async fn boot_warm_acp_fixture(
    cfg: MockBoatConfig,
    acp_cfg: Value,
) -> Result<(Kernel, Arc<MockBoatState>, AcpHostEndpoint), Box<dyn Error>> {
    let server = start_mock_boat_server(cfg).await?;
    let kernel = release::boot(&server, None).await?;
    let mut merged = acp_cfg;
    merged["api_key"] = json!("boat_e2e_key");
    merged["api_base"] = json!(format!("http://{}", server.addr));
    kv_put(&kernel, "acp_host_boat", "config", merged).await?;
    let first = claims::ensure(&kernel, "warm-init").await?;
    let _: Value = call_json(&kernel, ACP_BOAT_SERVICE, "sleep", &Value::Null).await?;
    *server.lock_telemetry() = MockBoatTelemetry::default();
    Ok((kernel, server, first))
}

#[tokio::test]
async fn warm_wake_fast_path_uses_direct_resume_renews_lease_and_skips_get_commands_host_and_manifest()
-> Result<(), Box<dyn Error>> {
    let (kernel, server, first) = boot_warm_acp_fixture(
        MockBoatConfig {
            ready_polls: 0,
            max_grant_ms: Some(700),
            long_cmd_delay_ms: 0,
            ..MockBoatConfig::default()
        },
        json!({
            "lease_active_ttl_secs": 2,
            "lease_renew_interval_ms": 400,
            "ready_poll_interval_ms": 15
        }),
    )
    .await?;
    server.lock_cfg().manifest_delay_ms = 1_500;
    kv_put(
        &kernel,
        "acp_host_boat",
        "proxy_release_v1",
        json!({"checked_ms": 1, "release": Value::Null}),
    )
    .await?;
    let woke = claims::ensure(&kernel, "warm-wake").await?;
    assert_eq!(woke.endpoint_url, first.endpoint_url);
    assert_eq!(woke.headers, first.headers);
    let tel = server.lock_telemetry();
    assert_eq!(tel.get_polls, 0);
    assert_eq!(tel.resume_calls, 1);
    assert_eq!(tel.health_calls, 1);
    assert!(tel.commands_seen.is_empty());
    assert_eq!(tel.host_calls, 0);
    assert_eq!(tel.manifest_calls, 0);
    assert!(!tel.patch_bodies.is_empty());
    assert_eq!(tel.not_ready_rejections, 0);
    Ok(())
}

#[tokio::test]
async fn warm_wake_renews_short_lease_during_delayed_health_probe() -> Result<(), Box<dyn Error>> {
    let (kernel, server, first) = boot_warm_acp_fixture(
        MockBoatConfig {
            ready_polls: 0,
            max_grant_ms: Some(500),
            long_cmd_delay_ms: 0,
            ..MockBoatConfig::default()
        },
        json!({
            "lease_active_ttl_secs": 2,
            "lease_renew_interval_ms": 200,
            "ready_poll_interval_ms": 15
        }),
    )
    .await?;
    server.lock_cfg().health_delay_ms = 900;
    let woke = claims::ensure(&kernel, "warm-delayed-health").await?;
    assert_eq!(woke.endpoint_url, first.endpoint_url);
    let tel = server.lock_telemetry();
    assert!(tel.commands_seen.is_empty());
    assert_eq!(tel.host_calls, 0);
    assert!(!tel.archived_mid_command);
    assert!(tel.patch_bodies.len() >= 2);
    Ok(())
}

#[tokio::test]
async fn warm_wake_falls_back_to_full_deploy_when_cached_health_fails()
-> Result<(), Box<dyn Error>> {
    let (kernel, server, first) = boot_warm_acp_fixture(
        MockBoatConfig {
            ready_polls: 0,
            max_grant_ms: None,
            long_cmd_delay_ms: 0,
            ..MockBoatConfig::default()
        },
        json!({"ready_poll_interval_ms": 10}),
    )
    .await?;
    server
        .lock_sandboxes()
        .get_mut("bx_e2e_1")
        .ok_or("missing vm")?
        .proxy_started = false;
    let woke = claims::ensure(&kernel, "warm-fallback").await?;
    assert_eq!(woke.endpoint_url, first.endpoint_url);
    let tel = server.lock_telemetry();
    assert_eq!(tel.get_polls, 0);
    assert_eq!(tel.resume_calls, 1);
    assert!(tel.health_calls >= 2);
    assert!(!tel.commands_seen.is_empty());
    assert_eq!(tel.host_calls, 0);
    Ok(())
}

#[tokio::test]
async fn acp_and_sandbox_boat_wait_through_archiving_then_resume_cleanly()
-> Result<(), Box<dyn Error>> {
    let (kernel, server, first) = boot_warm_acp_fixture(
        MockBoatConfig {
            ready_polls: 0,
            archiving_polls: 2,
            max_grant_ms: None,
            long_cmd_delay_ms: 0,
            ..MockBoatConfig::default()
        },
        json!({"ready_poll_interval_ms": 15}),
    )
    .await?;
    let woke = claims::ensure(&kernel, "archiving-acp").await?;
    assert_eq!(woke.endpoint_url, first.endpoint_url);
    {
        let tel = server.lock_telemetry();
        assert_eq!(tel.resume_calls, 2);
        assert_eq!(tel.not_ready_rejections, 1);
        assert!(tel.commands_seen.is_empty());
        assert_eq!(tel.host_calls, 0);
    }

    kv_put(
        &kernel,
        "sandbox_boat",
        "config",
        json!({
            "api_key": "boat_e2e_key",
            "api_base": format!("http://{}", server.addr),
            "ready_poll_interval_ms": 15
        }),
    )
    .await?;
    let req = build_long_exec_req("archiving-sb");
    let _: SandboxExecRes = call_json(&kernel, SANDBOX_BOAT_SERVICE, "exec", &req).await?;
    let _: ComputeStatus = call_json(
        &kernel,
        SANDBOX_BOAT_SERVICE,
        "sleep",
        &SandboxSessionReq {
            session_id: "archiving-sb".to_owned(),
        },
    )
    .await?;
    *server.lock_telemetry() = MockBoatTelemetry::default();
    let res: SandboxExecRes = call_json(&kernel, SANDBOX_BOAT_SERVICE, "exec", &req).await?;
    assert_eq!(res.result.exit_code, 0);
    let tel = server.lock_telemetry();
    assert_eq!(tel.resume_calls, 2);
    assert_eq!(tel.not_ready_rejections, 1);
    Ok(())
}

#[tokio::test]
async fn acp_and_sandbox_boat_abort_archiving_immediately_when_boat_accepts_resume()
-> Result<(), Box<dyn Error>> {
    let (kernel, server, first) = boot_warm_acp_fixture(
        MockBoatConfig {
            ready_polls: 0,
            archiving_polls: 5,
            archiving_resume: ArchivingResumePolicy::AbortStop,
            max_grant_ms: None,
            long_cmd_delay_ms: 0,
            ..MockBoatConfig::default()
        },
        json!({"ready_poll_interval_ms": 15}),
    )
    .await?;
    let woke = claims::ensure(&kernel, "abort-archiving-acp").await?;
    assert_eq!(woke.endpoint_url, first.endpoint_url);
    {
        let tel = server.lock_telemetry();
        assert_eq!(tel.get_polls, 0);
        assert_eq!(tel.resume_calls, 1);
        assert_eq!(tel.not_ready_rejections, 0);
        assert!(tel.commands_seen.is_empty());
        assert_eq!(tel.host_calls, 0);
    }

    kv_put(
        &kernel,
        "sandbox_boat",
        "config",
        json!({
            "api_key": "boat_e2e_key",
            "api_base": format!("http://{}", server.addr),
            "ready_poll_interval_ms": 15
        }),
    )
    .await?;
    let req = build_long_exec_req("abort-archiving-sb");
    let _: SandboxExecRes = call_json(&kernel, SANDBOX_BOAT_SERVICE, "exec", &req).await?;
    let _: ComputeStatus = call_json(
        &kernel,
        SANDBOX_BOAT_SERVICE,
        "sleep",
        &SandboxSessionReq {
            session_id: "abort-archiving-sb".to_owned(),
        },
    )
    .await?;
    *server.lock_telemetry() = MockBoatTelemetry::default();
    let res: SandboxExecRes = call_json(&kernel, SANDBOX_BOAT_SERVICE, "exec", &req).await?;
    assert_eq!(res.result.exit_code, 0);
    let tel = server.lock_telemetry();
    assert_eq!(tel.resume_calls, 1);
    assert_eq!(tel.not_ready_rejections, 0);
    Ok(())
}

#[path = "boat_ttl_lease_e2e/claims.rs"]
mod claims;
#[path = "boat_ttl_lease_e2e/pool.rs"]
mod pool;
#[path = "boat_ttl_lease_e2e/workspace.rs"]
mod workspace;

#[path = "boat_ttl_lease_e2e/lifecycle.rs"]
mod lifecycle;

#[path = "boat_ttl_lease_e2e/release.rs"]
mod release;
