#[cfg(target_arch = "wasm32")]
use std::cell::RefCell;
#[cfg(target_arch = "wasm32")]
use std::collections::BTreeSet;
#[cfg(target_arch = "wasm32")]
use std::rc::Rc;
#[cfg(target_arch = "wasm32")]
use std::sync::Arc;
#[cfg(target_arch = "wasm32")]
use std::sync::atomic::AtomicU64;

#[cfg(target_arch = "wasm32")]
use crate::{
    account, alarm, approval_resume, container_cf, exec_cf, http_cf, mcp_cf, pool, sandbox_cf,
    storage_do, stream_cf, workspace_commit,
};

#[cfg(target_arch = "wasm32")]
use futures_channel::oneshot;
#[cfg(target_arch = "wasm32")]
use nacho_acp_host_boat::LeaseLock;
#[cfg(target_arch = "wasm32")]
use nacho_contracts::agent::{ResumeReq, RunTurnReq};
#[cfg(target_arch = "wasm32")]
use nacho_contracts::runtime::ComputeState;
#[cfg(target_arch = "wasm32")]
use nacho_contracts::sandbox::SandboxSessionReq;
#[cfg(target_arch = "wasm32")]
use nacho_contracts::services;
#[cfg(target_arch = "wasm32")]
use nacho_contracts::storage::KvPutReq;
#[cfg(target_arch = "wasm32")]
use nacho_contracts::timer::ScheduleTimerReq;
#[cfg(target_arch = "wasm32")]
use nacho_contracts::tools::{TurnStatusReq, TurnStatusRes};
#[cfg(target_arch = "wasm32")]
use nacho_contracts::workspace::SnapshotReq;
#[cfg(target_arch = "wasm32")]
use nacho_kernel::{Kernel, KernelError, Payload};
#[cfg(target_arch = "wasm32")]
use serde::Serialize;
#[cfg(target_arch = "wasm32")]
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
#[cfg(target_arch = "wasm32")]
use worker::{
    Context as WorkerContext, DurableObject, Env, Request, Response, SqlStorage, State,
    durable_object, event,
};

#[cfg(target_arch = "wasm32")]
pub use exec_cf::CfExecRouterPlugin;
#[cfg(target_arch = "wasm32")]
pub use http_cf::CfHttpPlugin;
#[cfg(target_arch = "wasm32")]
pub use storage_do::DoSqliteStoragePlugin;
#[cfg(target_arch = "wasm32")]
use stream_cf::{StreamHub, sse_frame};

#[cfg(target_arch = "wasm32")]
mod boot;
#[cfg(target_arch = "wasm32")]
#[path = "channels_hub.rs"]
mod channels_hub;
mod client;
#[cfg(target_arch = "wasm32")]
mod events;
#[cfg(target_arch = "wasm32")]
mod fast_sql;
mod followup_queue;
#[cfg(target_arch = "wasm32")]
mod followups;
#[cfg(target_arch = "wasm32")]
pub(crate) mod inbound;
#[cfg(target_arch = "wasm32")]
mod plugins;
#[cfg(target_arch = "wasm32")]
pub(crate) mod turns;
#[cfg(target_arch = "wasm32")]
mod ui_ws;
#[cfg(target_arch = "wasm32")]
mod webhooks;
#[cfg(target_arch = "wasm32")]
pub(crate) use boot::Role;

#[cfg(target_arch = "wasm32")]
pub(crate) const SESSION_BINDING: &str = "NACHO_SESSION";
#[cfg(target_arch = "wasm32")]
const NOT_FOUND: &str = "not_found";
#[cfg(target_arch = "wasm32")]
pub(crate) const UI_OBJECT: &str = "ui";
#[cfg(target_arch = "wasm32")]
const WORKER_API_VERSION: u32 = 6;
#[cfg(target_arch = "wasm32")]
const SSE_KEEPALIVE_SECS: u64 = 15;
#[cfg(target_arch = "wasm32")]
pub(crate) const CALLER_ZONE_HEADER: &str = "x-nacho-caller-zone";
pub(crate) const CALLER_SESSION_HEADER: &str = "x-nacho-caller-session-id";
pub(crate) const PUBLIC_ORIGIN_HEADER: &str = "x-nacho-public-origin";

pub(crate) fn project_changes_view(
    val: &Value,
    view: Option<&str>,
    path: Option<&str>,
) -> Option<Value> {
    match view {
        Some("status") => {
            let source = val
                .get("source")
                .cloned()
                .unwrap_or_else(|| json!("isolate_vfs"));
            let status = val
                .get("status")
                .cloned()
                .unwrap_or_else(|| json!(nacho_contracts::projects::GitStatusRes::default()));
            Some(json!({ "source": source, "status": status }))
        }
        Some("diff") => {
            let source = val
                .get("source")
                .cloned()
                .unwrap_or_else(|| json!("isolate_vfs"));
            let mut diffs = val
                .get("diffs")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            if let Some(target) = path {
                let entry = diffs.remove(target);
                diffs.clear();
                if let Some(diff) = entry {
                    diffs.insert(target.to_owned(), diff);
                }
            }
            Some(json!({ "source": source, "diffs": diffs }))
        }
        _ => None,
    }
}

#[cfg(target_arch = "wasm32")]
fn has_other_sessions(sql: &SqlStorage, session_id: &str) -> bool {
    #[derive(serde::Deserialize)]
    struct FoundRow {
        #[serde(rename = "found")]
        _found: i64,
    }
    sql.exec(
        "SELECT 1 AS found FROM kv WHERE namespace = 'sessions' AND key != ? LIMIT 1",
        vec![session_id.into()],
    )
    .and_then(|cursor| cursor.to_array::<FoundRow>())
    .map_or(true, |rows| !rows.is_empty())
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn release() -> Value {
    let sequence = option_env!("GITHUB_RUN_NUMBER")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or_default();
    let sha = option_env!("GITHUB_SHA").unwrap_or("local");
    json!({
        "worker_api": WORKER_API_VERSION,
        "min_api": 6,
        "max_api": WORKER_API_VERSION,
        "do_schema": storage_do::SCHEMA_VERSION,
        "tag": option_env!("NACHO_CF_RELEASE_TAG").unwrap_or("cf-worker-latest"),
        "sequence": sequence,
        "git_sha": sha,
        "build_id": format!("cf-{sequence}-{sha}"),
    })
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn worker_failure(error: worker::Error) -> KernelError {
    KernelError::plugin("worker", error.to_string())
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn json_failure(error: serde_json::Error) -> KernelError {
    KernelError::Serialization(error.to_string())
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn json_response<T: Serialize>(value: &T, status: u16) -> Result<Response, KernelError> {
    Response::from_json(value)
        .map(|response| response.with_status(status))
        .map_err(worker_failure)
}

#[cfg(target_arch = "wasm32")]
fn error_status(error: &KernelError) -> u16 {
    match error {
        KernelError::ServiceNotFound(_) | KernelError::PluginNotFound(_) => 404,
        KernelError::Plugin { code, .. } if code == "workspace_conflict" => 409,
        KernelError::Plugin { code, .. } if code == "file_expired" => 410,
        KernelError::Plugin { code, .. } if code == "file_unavailable" => 404,
        _ => 500,
    }
}

#[cfg(target_arch = "wasm32")]
fn error_response(error: &KernelError, pool_env: Option<&Env>) -> worker::Result<Response> {
    let status = error_status(error);
    let body = match pool_env {
        Some(env) => pool::error::response(error, |s| pool::error::sanitize(env, s)),
        None if status == 409 => json!({"code":"workspace_conflict","error":error.to_string()}),
        None => json!({"error":error.to_string()}),
    };
    Response::from_json(&body).map(|response| response.with_status(status))
}

#[cfg(target_arch = "wasm32")]
fn payload_response(payload: Payload) -> Result<Response, KernelError> {
    let mut response = Response::from_bytes(payload.body).map_err(worker_failure)?;
    response
        .headers_mut()
        .set("content-type", &payload.content_type)
        .map_err(worker_failure)?;
    Ok(response)
}

#[cfg(target_arch = "wasm32")]
fn not_found_response() -> worker::Result<Response> {
    Response::from_json(&json!({ "error": NOT_FOUND })).map(|response| response.with_status(404))
}

#[cfg(target_arch = "wasm32")]
fn split_session_path(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix("/sessions/")?;
    let (session, tail) = rest.split_once('/').unwrap_or((rest, ""));
    if session.is_empty() {
        return None;
    }
    Some((session, tail))
}

#[cfg(target_arch = "wasm32")]
fn split_service_path(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix("service/")?;
    let (service, method) = rest.split_once('/')?;
    if service.is_empty() || method.is_empty() || method.contains('/') {
        return None;
    }
    Some((service, method))
}

#[cfg(target_arch = "wasm32")]
fn sanitize_public_origin(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let (scheme, rest) = trimmed.split_once("://")?;
    let host = rest.split('/').next()?;
    if host.is_empty()
        || host.contains('@')
        || host.contains('?')
        || host.contains('#')
        || host.eq_ignore_ascii_case("nacho.internal")
        || host.to_ascii_lowercase().ends_with(".internal")
    {
        return None;
    }
    let secure = scheme.eq_ignore_ascii_case("https");
    let local = scheme.eq_ignore_ascii_case("http")
        && (host.eq_ignore_ascii_case("localhost") || host.starts_with("127.0.0.1"));
    (secure || local).then(|| format!("{scheme}://{host}"))
}

#[cfg(target_arch = "wasm32")]
fn attach_public_origin(req: &mut Request, path: &str) -> worker::Result<()> {
    let authorized_device = req.headers().get("x-nacho-device-id")?.is_some();
    let scoped = path.starts_with("/sessions/");
    if !authorized_device || !scoped || path.ends_with("/mcp") {
        return Ok(());
    }
    let url = req.url()?;
    if let Some(origin) = sanitize_public_origin(&url.origin().ascii_serialization()) {
        req.headers_mut()?.set(PUBLIC_ORIGIN_HEADER, &origin)?;
    }
    Ok(())
}

#[cfg(target_arch = "wasm32")]
fn is_ui_path(path: &str) -> bool {
    matches!(
        path,
        "/ui" | "/ui/action" | "/ui/integrations/github" | "/ui/update" | "/ui/ws"
    )
}

#[cfg(target_arch = "wasm32")]
fn is_ui_route(path: &str) -> bool {
    path == ui_ws::REVOKE_PATH || is_ui_path(path)
}

#[cfg(target_arch = "wasm32")]
fn object_name(path: &str) -> Option<&str> {
    if path.starts_with("/sync/") || path == "/devices/ws" || path.starts_with("/devices/plugins/") {
        return Some(account::edge::OBJECT);
    }
    if is_ui_path(path) {
        return Some(UI_OBJECT);
    }
    if path.starts_with("/pool/") {
        return Some(sandbox_cf::SANDBOX_POOL_OBJECT);
    }
    let (id, endpoint) = split_session_path(path)?;
    if id.starts_with("zone:") || id.starts_with("plugin:") {
        return None;
    }
    match id {
        account::edge::OBJECT => None,
        UI_OBJECT | sandbox_cf::SANDBOX_POOL_OBJECT
            if endpoint != "status" && !endpoint.starts_with("service/") =>
        {
            None
        }
        _ => Some(id),
    }
}

#[cfg(target_arch = "wasm32")]
fn query_str(url: &worker::Url, key: &str) -> Option<String> {
    url.query_pairs()
        .find(|(name, _)| name.as_ref() == key)
        .map(|(_, value)| value.into_owned())
}

#[cfg(target_arch = "wasm32")]
fn query_u64(url: &worker::Url, key: &str) -> u64 {
    url.query_pairs()
        .find(|(name, _)| name.as_ref() == key)
        .and_then(|(_, value)| value.parse().ok())
        .unwrap_or_default()
}

#[cfg(target_arch = "wasm32")]
fn query_usize(url: &worker::Url, key: &str) -> Option<usize> {
    url.query_pairs()
        .find(|(name, _)| name.as_ref() == key)
        .and_then(|(_, value)| value.parse().ok())
}

#[cfg(target_arch = "wasm32")]
async fn body_payload(req: &mut Request) -> Result<Payload, KernelError> {
    let text = req.text().await.map_err(worker_failure)?;
    let value = if text.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&text).map_err(json_failure)?
    };
    Payload::json(&value)
}

#[cfg(target_arch = "wasm32")]
async fn read_json<T: DeserializeOwned>(req: &mut Request) -> Result<T, KernelError> {
    let text = req.text().await.map_err(worker_failure)?;
    serde_json::from_str(&text).map_err(json_failure)
}

#[cfg(target_arch = "wasm32")]
#[event(fetch)]
async fn fetch(req: Request, env: Env, _ctx: WorkerContext) -> worker::Result<Response> {
    let path = req.path();
    let mut req = req.clone_mut()?;
    if path.starts_with("/internal/") || path.starts_with("/sync/internal/") {
        return not_found_response();
    }
    req.headers_mut()?.delete(PUBLIC_ORIGIN_HEADER)?;
    req.headers_mut()?.delete("x-nacho-internal")?;
    req.headers_mut()?.delete(CALLER_ZONE_HEADER)?;
    req.headers_mut()?.delete(CALLER_SESSION_HEADER)?;
    if webhooks::route(&req).is_some() {
        req.headers_mut()?.delete(account::edge::DEVICE)?;
        let namespace = env.durable_object(SESSION_BINDING)?;
        return namespace
            .id_from_name(UI_OBJECT)?
            .get_stub()?
            .fetch_with_request(req)
            .await;
    }
    if let Some(denied) = account::edge::authorize(&mut req, &env, &path).await? {
        return Ok(denied);
    }
    attach_public_origin(&mut req, &path)?;
    if req.method().as_ref() == "GET" && path == "/health" {
        return Response::from_json(&json!({
            "ok": true,
            "capabilities": [
                "pool_revisions_v1", "boat_inventory_v1", "pool_busy_v1",
                "account_sync_v1", "pairing_challenge_v1", "account_watch_v1", "turn_watch_v1",
                "pause_resume_updates_v1","cloud_updates_v1", "git_smart_http_v1", "cloud_decisions_v1",
                "integration_settings_v1", "followups_push_v1", "device_relay_v1",
                "ui_ws_v1"
            ],
            "worker_api": WORKER_API_VERSION,
            "release": release(),
            "version": env!("CARGO_PKG_VERSION"),
        }));
    }
    let Some(name) = object_name(&path) else {
        return not_found_response();
    };
    let namespace = env.durable_object(SESSION_BINDING)?;
    let stub = namespace.id_from_name(name)?.get_stub()?;
    let revocation = (path == "/sync/devices/revoke").then(|| req.clone().ok());
    let response = stub.fetch_with_request(req).await?;
    if let Some(probe) = revocation {
        account::edge::invalidate();
        ui_ws::notify_revoked(&env, &response, probe).await;
    }
    Ok(response)
}

#[cfg(target_arch = "wasm32")]
#[durable_object]
#[derive(Clone)]
pub struct NachoSessionDo {
    role: Rc<std::cell::Cell<Role>>,
    dynamic: Arc<crate::plugin_store::DynamicPlugins>,
    account_ready: std::cell::Cell<bool>,
    fast_tables_ready: std::cell::Cell<bool>,
    last_turn: Rc<std::cell::Cell<Option<u64>>>,

    orchestration_recovered: std::cell::Cell<bool>,
    origin: Arc<std::sync::OnceLock<String>>,
    automations: Arc<nacho_automations::AutomationsNativePlugin>,
    kernel: Rc<std::cell::OnceCell<Kernel>>,
    exec: Rc<std::cell::OnceCell<Arc<CfExecRouterPlugin>>>,
    session_gates: crate::exec_cf::SessionGates,
    boot: Rc<LeaseLock>,
    alarms: Arc<alarm::Owner>,
    resume_inflight: Rc<RefCell<BTreeSet<String>>>,
    updates: Rc<pool::updates::Coordinator>,
    turn_gate: Rc<pool::turn_gate::TurnGate>,
    ui_push: Rc<ui_ws::PushGate>,
    hub: StreamHub,
    turns: turns::TurnHost,
    state: Arc<State>,
    env: Env,
}

#[cfg(target_arch = "wasm32")]
async fn bind_repo_id(
    env: &Env,
    body: &crate::workspace::Commit,
    meta: Option<&nacho_contracts::session::SessionMeta>,
) -> Result<Option<u64>, KernelError> {
    let Some(origin) = body.origin.as_deref() else {
        return Ok(None);
    };
    let parsed = crate::git_cf::binding::parse_origin(origin)
        .map_err(|error| KernelError::plugin(error.code, error.message))?;
    if parsed.canonical != origin {
        return Err(KernelError::plugin(
            "invalid_origin",
            "Workspace origin must be canonical HTTPS.",
        ));
    }
    let response = crate::github_authority::internal::ui_call(
        env,
        meta,
        "/internal/github/repo-identity",
        json!({"owner": parsed.owner, "repo": parsed.repo}),
    )
    .await
    .map_err(|error| KernelError::plugin(error.code, error.message))?;
    if response.status >= 400 {
        return Err(KernelError::plugin(
            "github_repo_identity_unavailable",
            response.value["message"]
                .as_str()
                .unwrap_or("Cloud GitHub repository identity check failed."),
        ));
    }
    let value = response.value;
    if value.is_null() {
        return Ok(None);
    }
    let id = value["id"].as_u64().ok_or_else(|| {
        KernelError::plugin(
            "github_repo_identity_invalid",
            "Invalid repository identity.",
        )
    })?;
    let full_name = value["full_name"].as_str().ok_or_else(|| {
        KernelError::plugin(
            "github_repo_identity_invalid",
            "Invalid repository identity.",
        )
    })?;
    let expected = format!("{}/{}", parsed.owner, parsed.repo);
    if !full_name.eq_ignore_ascii_case(&expected) {
        return Err(KernelError::plugin(
            "github_repo_identity_mismatch",
            "Repository origin does not match the configured GitHub repository.",
        ));
    }
    Ok(Some(id))
}

#[cfg(target_arch = "wasm32")]
impl NachoSessionDo {
    fn role(&self) -> Role {
        self.role.get()
    }

    fn ensure_fast_tables(&self, sql: &SqlStorage) -> Result<(), KernelError> {
        if !self.fast_tables_ready.get() {
            storage_do::ensure_tables(sql)?;
            self.fast_tables_ready.set(true);
        }
        Ok(())
    }

    async fn dispatch_pool_route(
        &self,
        method: &str,
        req: &mut Request,
    ) -> Result<Response, KernelError> {
        let kernel = self.kernel().await?;
        let runtime = pool::Runtime {
            kernel: &kernel,
            state: &self.state,
            env: &self.env,
            owner: &self.alarms,
            updates: &self.updates,
            turn_gate: &self.turn_gate,
            last_turn: &self.last_turn,
        };
        let mut response = pool::dispatch(&runtime, method, req).await?;
        if let Ok(rev) = pool::revision(&self.state.storage().sql()) {
            let _ = response
                .headers_mut()
                .set("x-pool-revision", &rev.to_string());
        }
        Ok(response)
    }
    fn status(&self, kernel: &Kernel) -> Result<Response, KernelError> {
        let mut value = serde_json::to_value(kernel.status()).map_err(json_failure)?;
        value["release"] = release();
        value["role"] = json!(self.role());
        json_response(&value, 200)
    }

    fn index_thread(
        &self,
        id: &str,
        deleted: bool,
        previous: Option<nacho_contracts::session::SessionMeta>,
    ) {
        if self.role() == Role::Session {
            let env = self.env.clone();
            let sql = self.state.storage().sql();
            let id = id.to_owned();
            self.state.wait_until(async move {
                account::publish(
                    env.clone(),
                    sql,
                    id.clone(),
                    account::Publication {
                        deleted,
                        previous,
                        ..Default::default()
                    },
                )
                .await;
                if deleted {
                    crate::decisions_bridge::delete_root(&env, &id).await;
                }
            });
        }
    }

    async fn scope_service(&self,service:&str,method:&str,value:&mut Value)->Result<Option<Response>,KernelError>{
        if self.role() == Role::Session
            && matches!(
                service,
                services::ORCHESTRATION | services::GITHUB | services::SWARM
            )
        {
            if value.is_null() {
                *value = json!({});
            }
            if value.is_object() {
                let meta = crate::peer_threads::authority(&self.state, &self.env)?;
                if service == services::SWARM {
                    value["session_id"] = json!(meta.id);
                } else if service == services::ORCHESTRATION {
                    value["caller_session_id"] = json!(meta.id);
                    if method == "delegate_task" {
                        value["parent_session_id"] = json!(meta.id)
                    }
                } else if !value["session_id"].as_str().is_some_and(|id| {
                    turns::session_meta(&self.state.storage().sql(), id).is_some()
                }) {
                    value["session_id"] = json!(meta.id);
                }
            }
        }
        if self.role() == Role::Session
            && service == services::PERMISSIONS
            && matches!(method, "evaluate" | "accessible_zones")
        {
            let meta = crate::peer_threads::authority(&self.state, &self.env)?;
            if !value.is_object() {
                return json_response(&json!({"code":"invalid_request"}), 400).map(Some);
            }
            value["session_id"] = json!(meta.id);
        }
        if service == services::PERMISSIONS && method == "delete_zone" {
            let result = account::edge::internal(&self.env, "/internal/zone-in-use", None, value)
                .await
                .map_err(worker_failure)?;
            if result["in_use"] != false {
                return json_response(&json!({"code":"zone_in_use"}), 409).map(Some);
            }
        }
        Ok(None)
    }

    async fn call_service(
        &self,
        kernel: &Kernel,
        path: &str,
        req: &mut Request,
    ) -> Result<Response, KernelError> {
        let Some((service, method)) = split_service_path(path) else {
            return json_response(&json!({ "error": "invalid_service_path" }), 400);
        };
        let input = body_payload(req).await?;
        let mut value: Value = input.parse_json()?;
        if let Some(response)=self.scope_service(service,method,&mut value).await?{return Ok(response)}
        let input=Payload::json(&value)?;
        if !(self.role() == Role::Ui && service == services::PERMISSIONS)
            && pool::blocked(service, method, &value, self.role() == Role::Pool)
        {
            return json_response(&json!({"error":"use_pool_management"}), 403);
        }
        if self.role() == Role::Session
            && service == services::ORCHESTRATION
            && matches!(
                method,
                "orchestrator_capabilities" | "delegate_task" | "launch_thread" | "send_to_thread"
            )
        {
            hydrate_session_providers(kernel).await;
        }
        if self.role() == Role::Pool
            && service == services::SANDBOXES
            && method == "record_usage"
            && value.get("operation_id").is_some()
        {
            return pool::usage_request(kernel, self.state.as_ref(), value);
        }
        let target = match (service, method) {
            (
                services::SESSION,
                "create_session" | "set_title" | "set_archived" | "delete_session",
            ) => Some("id"),
            (services::SESSION, "append_event") | (services::LOOP, "run_turn" | "resume") => {
                Some("session_id")
            }
            _ => None,
        };
        let id = target.and_then(|key| value[key].as_str().map(str::to_owned));
        let previous = id
            .as_deref()
            .filter(|_| method == "delete_session")
            .and_then(|id| turns::session_meta(&self.state.storage().sql(), id));
        let output = kernel.call_service(service, method, input).await?;
        if let Some(id) = id
            && self.owns_name(&id)
        {
            if method == "delete_session" {
                crate::input_files::clear_root(
                    &self.env,
                    &self.state.id().to_string(),
                    &self.state.storage().sql(),
                )
                .await?;
            }
            self.index_thread(&id, method == "delete_session", previous);
        }
        payload_response(output)
    }

    async fn turn_status(
        &self,
        kernel: &Kernel,
        session_id: &str,
        req: &Request,
    ) -> Result<Response, KernelError> {
        let url = req.url().map_err(worker_failure)?;
        let logical = query_str(&url, "child")
            .or_else(|| query_str(&url, "session_id"))
            .filter(|child| !child.trim().is_empty() && child != session_id);
        let logical = match logical {
            None => session_id.to_owned(),
            Some(child) => {
                let target = crate::mcp_route::McpTarget {
                    root: session_id.to_owned(),
                    child: Some(child),
                };
                match crate::mcp_route::resolve_mcp_session(kernel, &target).await {
                    Ok(id) => id,
                    Err((code, message)) => {
                        let status = match code {
                            403 => 403,
                            404 => 404,
                            _ => 400,
                        };
                        return json_response(&json!({"error": message}), status);
                    }
                }
            }
        };
        let status = self.turns.turn_status(kernel, &logical).await?;
        json_response(&status, 200)
    }

    fn fast_events(&self, session_id: &str, req: &Request) -> Result<Response, KernelError> {
        let sql = self.state.storage().sql();
        self.ensure_fast_tables(&sql)?;
        let url = req.url().map_err(worker_failure)?;
        let child = query_str(&url, "child");
        let may_have_children = child.is_none() && has_other_sessions(&sql, session_id);
        let poll = events::EventPoll {
            session_id: session_id.to_owned(),
            child,
            after_seq: query_u64(&url, "after_seq"),
            before_seq: query_str(&url, "before_seq").and_then(|raw| raw.parse().ok()),
            limit: query_usize(&url, "limit"),
            max_bytes: query_usize(&url, "max_bytes"),
            may_have_children,
        };
        events::response(sql, poll)
    }

    async fn commit_workspace(
        &self,
        session_id: &str,
        req: &mut Request,
    ) -> Result<Response, KernelError> {
        let sql = self.state.storage().sql();
        self.ensure_fast_tables(&sql)?;
        let body: crate::workspace::Commit = read_json(req).await?;
        let repo_id = match bind_repo_id(
            &self.env,
            &body,
            turns::session_meta(&sql, session_id).as_ref(),
        )
        .await
        {
            Ok(id) => id,
            Err(err) => return error_response(&err, None).map_err(worker_failure),
        };
        self.kernel().await?;
        let exec = self
            .exec
            .get()
            .ok_or_else(|| KernelError::plugin("unavailable", "No workspace"))?;
        let _owner = exec.lock_session(session_id).await;
        match workspace_commit::commit(
            (exec, &self.env),
            self.state.as_ref(),
            session_id,
            body,
            repo_id,
        )
        .await
        {
            Ok(ack) => json_response(&ack, 200),
            Err(err) => error_response(&err, None).map_err(worker_failure),
        }
    }

    fn fast_turn_status(
        &self,
        session_id: &str,
        req: &Request,
    ) -> Result<Option<Response>, KernelError> {
        let url = req.url().map_err(worker_failure)?;
        let child = query_str(&url, "child")
            .or_else(|| query_str(&url, "session_id"))
            .filter(|id| !id.trim().is_empty() && id != session_id);
        let target = child.as_deref().unwrap_or(session_id);
        if self.hub.is_root_session(target) {
            return Ok(None);
        }
        let sql = self.state.storage().sql();
        self.ensure_fast_tables(&sql)?;
        if let Some(child_id) = child.as_deref()
            && !fast_sql::is_descendant_subagent(&sql, session_id, child_id)?
        {
            return Ok(None);
        }
        let status = fast_sql::idle_turn_status(&sql, target)?;
        Ok(Some(json_response(&status, 200)?))
    }

    async fn try_fast_session(
        &self,
        session_id: &str,
        endpoint: &str,
        req: &mut Request,
    ) -> Result<Option<Response>, KernelError> {
        match (req.method().as_ref(), endpoint) {
            ("GET", "turn/stream") => {
                let idle = if self.role() == Role::Session {
                    self.ensure_fast_tables(&self.turns.sql())?;
                    let list = self.turns.queue.list(session_id)?;
                    self.hub.seed_followups(session_id, json!(list));
                    Some(list)
                } else {
                    None
                };
                turns::sse_response(self.hub.attach(session_id), idle).map(Some)
            }
            ("GET", "events") => Ok(Some(self.fast_events(session_id, req)?)),
            ("GET", "turn/status") => self.fast_turn_status(session_id, req),
            (
                "POST",
                "service/service.loop/followups_read" | "service/service.loop/followups_apply",
            ) if self.role() == Role::Session => self
                .fast_followups(session_id, endpoint, req)
                .await
                .map(Some),
            ("GET", "workspace/manifest") => {
                let sql = self.state.storage().sql();
                self.ensure_fast_tables(&sql)?;
                let mut head = workspace_commit::head(&sql, session_id)?;
                let db = crate::workspace_broker::Store::new(self.state.storage());
                head["owner"] = json!(
                    crate::workspace_broker::status(&db, session_id)
                        .map_err(|e| KernelError::plugin("workspace_sync", e))?
                );
                Ok(Some(json_response(&head, 200)?))
            }
            ("POST", "workspace/batch") => {
                let sql = self.state.storage().sql();
                self.ensure_fast_tables(&sql)?;
                let batch = read_json(req).await?;
                let ack = workspace_commit::stage(&sql, session_id, batch)?;
                Ok(Some(json_response(&ack, 200)?))
            }
            ("POST", "workspace/commit") => Ok(Some(self.commit_workspace(session_id, req).await?)),
            _ => Ok(None),
        }
    }

    async fn compute_status(
        &self,
        kernel: &Kernel,
        session_id: &str,
    ) -> Result<Response, KernelError> {
        let req = SandboxSessionReq {
            session_id: session_id.to_owned(),
        };
        if let Ok(out) = kernel
            .call_service(services::SANDBOXES, "compute_status", Payload::json(&req)?)
            .await
            && let Ok(status) = out.parse_json::<nacho_contracts::runtime::ComputeStatus>()
            && status.state != ComputeState::None
        {
            return json_response(&status, 200);
        }
        let status = container_cf::status(&self.env,&self.state.storage().sql(), session_id).await;
        json_response(&status, 200)
    }

    async fn demote(
        &self,
        id: &str,
        expected: Option<&str>,
        generation: Option<u64>,
    ) -> Result<(), KernelError> {
        self.kernel().await?;
        let exec = self
            .exec
            .get()
            .ok_or_else(|| KernelError::plugin("workspace", "Not mounted"))?;
        let ctx = exec
            .mounted_ctx()
            .ok_or_else(|| KernelError::plugin("workspace", "Missing context"))?;
        let _command = exec
            .gates()
            .idle(id)
            .ok_or_else(|| KernelError::plugin("workspace_busy", "Command still running"))?;
        let _gate = exec
            .gates()
            .try_lock(id)
            .ok_or_else(|| KernelError::plugin("workspace_busy", "Workspace in use"))?;
        let failure = |e| KernelError::plugin("workspace_owner", e);
        let state = crate::workspace_broker::status(&exec.broker, id).map_err(failure)?;
        if state.owner_kind == "isolate" && expected.is_none() {
            return Ok(());
        }
        if expected.is_some() && (generation.is_none() || state.owner_kind != "container")
            || expected.is_some_and(|vm| Some(vm) != state.owner_instance_id.as_deref())
            || generation.is_some_and(|epoch| epoch != state.epoch)
        {
            return Err(KernelError::plugin(
                "workspace_conflict",
                "Retiring owner changed",
            ));
        }
        crate::workspace_broker::demote(&exec.broker, &self.env, &ctx, id)
            .await
            .map_err(failure)?;
        if state.owner_kind == "boat" && expected.is_none() {
            ctx.call_service(
                "service.sandbox.boat",
                "sleep",
                Payload::json(&json!({"session_id":id}))?,
            )
            .await?;
        }
        Ok(())
    }

    async fn demote_idle(&self) -> Result<(), KernelError> {
        if self.role() != Role::Session {
            return Ok(());
        }
        let db = crate::workspace_broker::Store::new(self.state.storage());
        let due = self.alarms.idle_workspaces().await?;
        alarm::demote_due(
            due,
            async |vm, generation, slice| {
                crate::deadline::within(slice, self.demote_one(&db, vm, generation)).await
            },
            |vm, why| worker::console_warn!("Idle handoff failed for {}: {}", vm, why),
        )
        .await;
        Ok(())
    }

    async fn demote_one(
        &self,
        db: &crate::workspace_broker::Store,
        vm: &str,
        generation: u64,
    ) -> Result<(), KernelError> {
        if let Some(id) = crate::workspace_broker::workspace_for_vm(db, vm)
            .map_err(|e| KernelError::plugin("workspace_owner", e))?
        {
            let Some(_command) = self.session_gates.idle(&id) else {
                return Ok(());
            };
            let _gate = self.session_gates.lock(&id).await;
            let Some(_retirement) = self.alarms.reserve_retirement(vm, generation).await? else {
                return Ok(());
            };
            if crate::workspace_broker::workspace_for_vm(db, vm)
                .map_err(|e| KernelError::plugin("workspace_owner", e))?
                .as_deref()
                != Some(&id)
            {
                return Ok(());
            }
            self.kernel().await?;
            let ctx = self
                .exec
                .get()
                .and_then(|exec| exec.mounted_ctx())
                .ok_or_else(|| KernelError::plugin("workspace", "Missing context"))?;
            crate::workspace_broker::demote(db, &self.env, &ctx, &id)
                .await
                .map_err(|e| KernelError::plugin("workspace_owner", e))?;
            self.alarms.stop_idle_generation(vm, generation).await?;
        } else {
            self.alarms.stop_idle_generation(vm, generation).await?;
        }
        Ok(())
    }

    async fn compute_sleep(
        &self,
        kernel: &Kernel,
        session_id: &str,
    ) -> Result<Response, KernelError> {
        let db = crate::workspace_broker::Store::new(self.state.storage());
        let state = crate::workspace_broker::status(&db, session_id)
            .map_err(|e| KernelError::plugin("workspace_owner", e))?;
        if state.owner_kind != "container" {
            self.demote(session_id, None, None).await?;
            return self.compute_status(kernel, session_id).await;
        }
        match container_cf::sleep(&self.env,&self.state.storage().sql(), session_id).await {
            Ok(status) => json_response(&status, 200),
            Err(err) => json_response(&json!({ "error": err }), 400),
        }
    }

    async fn journal_view(
        &self,
        session_id: &str,
        url: &worker::Url,
    ) -> Result<Option<Value>, KernelError> {
        let Some(exec) = self.exec.get() else {
            return Ok(None);
        };
        let cursor = query_str(url, "epoch")
            .and_then(|v| v.parse().ok())
            .zip(query_str(url, "seq").and_then(|v| v.parse().ok()));
        crate::workspace_broker::pull(
            &exec.broker,
            session_id,
            cursor,
            query_str(url, "after").as_deref(),
        )
        .map_err(|e| KernelError::plugin("workspace_sync", e))
    }
    async fn remote_changes(
        &self,
        kernel: &Kernel,
        session_id: &str,
        req: &Request,
    ) -> Result<Response, KernelError> {
        let url = req.url().map_err(worker_failure)?;
        let view = query_str(&url, "view");
        let path = query_str(&url, "path");
        if view.as_deref() == Some("journal")
            && let Some(delta) = self.journal_view(session_id, &url).await?
        {
            return json_response(&delta, 200);
        }
        let sandbox_req = SandboxSessionReq {
            session_id: session_id.to_owned(),
        };
        let out = kernel
            .call_service(
                services::SANDBOXES,
                "remote_changes",
                Payload::json(&sandbox_req)?,
            )
            .await?;
        let val = out.parse_json::<Value>()?;
        if let Some(projected) = project_changes_view(&val, view.as_deref(), path.as_deref()) {
            return json_response(&projected, 200);
        }
        let sql = self.state.storage().sql();
        let receipt = workspace_commit::receipt(&sql, session_id)?;
        let delta = self
            .journal_view(session_id, &url)
            .await?
            .unwrap_or_default();
        let changes = workspace_commit::changes(receipt, delta, val)?;
        json_response(&changes, 200)
    }

    async fn get_workspace(
        &self,
        kernel: &Kernel,
        session_id: &str,
    ) -> Result<Response, KernelError> {
        let snapshot = SnapshotReq {
            session_id: session_id.to_owned(),
        };
        let output = kernel
            .call_service(services::WORKSPACE, "snapshot", Payload::json(&snapshot)?)
            .await?;
        payload_response(output)
    }

    async fn ui_snapshot(
        &self,
        kernel: &Kernel,
        req: &Request,
        include_surfaces: bool,
    ) -> Result<Response, KernelError> {
        let input = client::input(req, json!({ "include_surfaces": include_surfaces }))?;
        let output = kernel
            .call_service(services::UI, "get_snapshot", input)
            .await?;
        payload_response(output)
    }

    async fn session_ui_update(
        &self,
        kernel: &Kernel,
        req: &Request,
    ) -> Result<Response, KernelError> {
        let url = req.url().map_err(worker_failure)?;
        let since = query_u64(&url, "since");
        let input = client::input(
            req,
            nacho_contracts::ui::UiUpdateReq {
                since_version: (since > 0).then_some(since),
                include_surfaces: Some(false),
                bypass_cache: false,
            },
        )?;
        let output = kernel
            .call_service(services::UI, "get_update", input)
            .await?;
        payload_response(output)
    }

    async fn ui_action(&self, kernel: &Kernel, req: &mut Request) -> Result<Response, KernelError> {
        let action: nacho_contracts::ui::UiActionReq = read_json(req).await?;
        let input = client::input(req, action)?;
        let output = kernel
            .call_service(services::UI, "dispatch_action", input)
            .await?;
        payload_response(output)
    }

    async fn dispatch_ui(&self, path: &str, req: &mut Request) -> Result<Response, KernelError> {
        if self.role() != Role::Ui {
            return json_response(&json!({ "error": NOT_FOUND }), 404);
        }
        if path == ui_ws::REVOKE_PATH {
            return self.ui_revoke(req).await;
        }
        let kernel = self.kernel().await?;
        match (req.method().as_ref(), path) {
            ("GET", "/ui") => self.ui_snapshot(&kernel, req, true).await,
            ("POST", "/ui/action") => self.ui_action(&kernel, req).await,
            ("GET", "/ui/update") => self.session_ui_update(&kernel, req).await,
            ("GET", "/ui/ws") => self.ui_ws(&kernel, req).await,
            ("GET" | "POST", "/ui/integrations/github") => {
                crate::github_authority::http::dispatch_settings(
                    &self.state,
                    &self.env,
                    &kernel,
                    req,
                )
                .await
            }
            _ => json_response(&json!({ "error": NOT_FOUND }), 404),
        }
    }

    async fn fire_updates(
        &self,
        sql: SqlStorage,
        due: Vec<ScheduleTimerReq>,
        now: u64,
    ) -> worker::Result<()> {
        let role = self.role();
        let (resume_timers, mut timers) = if role == Role::Session {
            due.into_iter()
                .partition(|timer| approval_resume::is_resume_timer(&timer.topic))
        } else {
            (Vec::new(), due)
        };
        let watchdog = timers.iter().any(|t| t.topic == "runtime.update.watchdog");
        timers.retain(|t| t.topic != "runtime.update.watchdog");
        if role == Role::Pool {
            self.update_context()
                .reconcile(true)
                .await
                .map_err(|e| worker::Error::RustError(e.to_string()))?;
        }
        let recovering = role == Role::Session;
        let recover_orch = recovering && !self.orchestration_recovered.get();
        let intents = if recovering {
            record_resume_timers(&sql, &resume_timers, now)
                .map_err(|error| worker::Error::RustError(error.to_string()))?
        } else {
            Vec::new()
        };
        if !timers.is_empty() || !intents.is_empty() || recover_orch || watchdog && recovering {
            let kernel = self
                .load_kernel(true)
                .await
                .map_err(|e| worker::Error::RustError(e.to_string()))?;
            if watchdog && recovering {
                self.turns
                    .watchdog(&kernel)
                    .await
                    .map_err(|e| worker::Error::RustError(e.to_string()))?;
            }
            self.spawn_resume_tasks(kernel.clone(), sql.clone(), intents)
                .await;
            if !timers.is_empty() || recover_orch {
                if recover_orch {
                    self.orchestration_recovered.set(true);
                }
                self.dispatch_alarm_timers(kernel, timers, recover_orch);
            }
        }
        Ok(())
    }
    fn dispatch_alarm_timers(
        &self,
        kernel: Kernel,
        mut timers: Vec<ScheduleTimerReq>,
        recover: bool,
    ) {
        timers.retain(|timer| {
            if !matches!(
                timer.topic.as_str(),
                approval_resume::EXTERNAL_RECOVERY_TOPIC
                    | "orchestration.wake_parent"
                    | "orchestration.reconcile"
            ) {
                return true;
            }
            let kernel = kernel.clone();
            let timer = timer.clone();
            self.state.wait_until(async move {
                emit_alarm_timer(&kernel, timer).await;
            });
            false
        });
        if recover {
            let kernel = kernel.clone();
            self.state.wait_until(async move {
                recover_orchestration(&kernel).await;
            });
        }
        if !timers.is_empty() {
            self.state.wait_until(run_alarm_timers(kernel, timers));
        }
    }

    fn owns_name(&self, name: &str) -> bool {
        self.env
            .durable_object(SESSION_BINDING)
            .and_then(|ns| ns.id_from_name(name).map(|id| id == self.state.id()))
            .unwrap_or(false)
    }

    fn role_owner(state: &State, env: &Env) -> Role {
        let role = Role::of(state, env);
        if role == Role::Account
            && let Ok(pair) = worker::worker_sys::WebSocketRequestResponsePair::new("ping", "pong")
        {
            state.set_websocket_auto_response(&pair);
        }
        role
    }
    fn update_context(&self) -> pool::updates::pause::Context {
        pool::updates::pause::Context {
            sql: self.state.storage().sql(),
            env: self.env.clone(),
            gate: self.turn_gate.clone(),
            alarms: self.alarms.clone(),
            coord: self.updates.clone(),
        }
    }
    fn notify_activity(&self) {
        let env = self.env.clone();
        self.state.wait_until(async move {
            crate::account::notify_pool_changed(&env).await;
        });
    }
    async fn dispatch_pool_turn(
        &self,
        path: &str,
        req: &mut Request,
    ) -> Result<Option<Response>, KernelError> {
        match path {
            "/internal/update-status" | "/internal/update-unqueue" => {
                let body: Value = read_json(req).await?;
                let ctx = self.update_context();
                let active = pool::updates::current(&ctx.sql)?;
                if path.ends_with("unqueue")
                    && let Some(a) = &active
                {
                    ctx.unqueue(
                        body["session_id"].as_str().unwrap_or_default(),
                        &a.update_id,
                    )?;
                }
                json_response(&json!({"active":active.is_some_and(|a|a.phase!=pool::updates::UpdatePhase::Resuming && a.update_id==body["update_id"])}),200).map(Some)
            }
            "/internal/turn-gate" | "/internal/turn-heartbeat" => {
                let body: Value = read_json(req).await?;
                let heartbeat = path.ends_with("heartbeat");
                let result = self.update_context().admit(&body, heartbeat)?;
                if result["admitted"] == true {
                    if !heartbeat {
                        self.notify_activity();
                    }
                    let now = js_sys::Date::now() as u64;
                    self.last_turn.set(Some(now));
                    self.alarms.note_turn_heartbeat(now).await;
                }
                json_response(&if heartbeat { json!(true) } else { result }, 200).map(Some)
            }
            "/internal/turn-end" => {
                let now = js_sys::Date::now() as u64;
                let body: Value = read_json(req).await.unwrap_or_default();
                let session_id = body["session_id"].as_str().unwrap_or_default();
                let idle = self.turn_gate.finish_turn(session_id, now)?;
                self.update_context().progress()?;
                if idle {
                    self.last_turn.set(None);
                    self.alarms.clear_turn_heartbeat().await;
                }
                self.notify_activity();
                json_response(&true, 200).map(Some)
            }
            _ => Ok(None),
        }
    }

    async fn session_update(
        &self,
        path: &str,
        req: &mut Request,
    ) -> Result<Option<Response>, KernelError> {
        if req.method() == worker::Method::Post
            && matches!(path, "/internal/update-pause" | "/internal/update-resume")
        {
            let body: Value = read_json(req).await?;
            let kernel = self.kernel().await?;
            let ok = self
                .turns
                .update_endpoint(&kernel, &body, path.ends_with("pause"))
                .await?;
            return json_response(&json!({"ok":ok}), 200).map(Some);
        }
        Ok(None)
    }
    async fn dispatch_pool_internal(
        &self,
        path: &str,
        req: &mut Request,
    ) -> Result<Option<Response>, KernelError> {
        if self.role() == Role::Session {
            return self.session_update(path, req).await;
        }
        if self.role() != Role::Pool {
            return Ok(None);
        }
        if req.method() == worker::Method::Post
            && let Some(response) = self.dispatch_pool_turn(path, req).await?
        {
            return Ok(Some(response));
        }
        match (req.method().as_ref(), path) {
            ("POST", "/internal/setup") => {
                let setup = pool::setup(&self.kernel().await?).await?;
                return json_response(&setup, 200).map(Some);
            }
            ("GET", "/pool/busy") => {
                let now = js_sys::Date::now() as u64;
                let leases = self.alarms.busy().await?;
                let busy = leases
                    || self.updates.is_busy()
                    || self.turn_gate.has_active_turns(now)
                    || crate::busy::recent(self.last_turn.get(), now);
                let mut response = json_response(&json!({"busy":busy}), 200)?;
                response
                    .headers_mut()
                    .set("cache-control", "no-store")
                    .map_err(worker_failure)?;
                return Ok(Some(response));
            }
            _ => {}
        }
        if path == "/internal/workspace-proof" {
            let proof = pool::workspace_proof(&self.kernel().await?, read_json(req).await?).await?;
            return Ok(Some(proof));
        }
        if path == "/internal/projection" {
            self.kernel().await?;
            let body = json!({"revision":pool::revision(&self.state.storage().sql())?});
            return json_response(&body, 200).map(Some);
        }
        if path == "/internal/acp-grant" && req.method().as_ref() == "POST" {
            let kernel = self.kernel().await?;
            let runtime = pool::Runtime {
                kernel: &kernel,
                state: &self.state,
                env: &self.env,
                owner: &self.alarms,
                updates: &self.updates,
                turn_gate: &self.turn_gate,
                last_turn: &self.last_turn,
            };
            return pool::grant(&runtime, read_json(req).await?).await.map(Some);
        }
        Ok(None)
    }

    async fn dispatch_orchestration_internal(
        &self,
        path: &str,
        req: &mut Request,
    ) -> Result<Response, KernelError> {
        if self.role() != Role::Session {
            return not_found_response().map_err(worker_failure);
        }
        self.remember_origin(req);
        let kernel = self.kernel().await?;
        if path == "/internal/orchestration/file" {
            let exec = self
                .exec
                .get()
                .ok_or_else(|| KernelError::plugin("unavailable", "No workspace"))?;
            let mut body: Value = read_json(req).await?;
            let target = crate::peer_threads::authority(&self.state, &self.env)?;
            if !inbound::allowed(
                &self.state,
                &self.env,
                req,
                &target.zone_id,
                "orchestration.transfer_file",
            )
            .await
            {
                return json_response(&json!({"code":"thread_not_found"}), 404);
            }
            body["caller"] = json!(
                req.headers()
                    .get(CALLER_SESSION_HEADER)
                    .map_err(worker_failure)?
            );
            return match exec.receive_file(Payload::json(&body)?).await {
                Ok(value) => json_response(&value, 200),
                Err(error) => crate::peer_threads::error_json(error),
            };
        }
        let ctx = crate::peer_threads::InternalContext {
            state: &self.state,
            env: &self.env,
            kernel: &kernel,
            turns: &self.turns,
        };
        crate::peer_threads::dispatch_internal(&ctx, path, req).await
    }

    async fn github(&self, path: &str, req: &mut Request) -> Result<Response, KernelError> {
        if self.role() != Role::Ui {
            return not_found_response().map_err(worker_failure);
        }
        let kernel = self.kernel().await?;
        crate::github_authority::http::dispatch_internal(&self.state, &self.env, &kernel, path, req)
            .await
    }
    async fn git_route(&self, path: &str, req: &mut Request) -> Result<Response, KernelError> {
        if self.role() != Role::Session {
            return not_found_response().map_err(worker_failure);
        }
        let kernel = if path == "/internal/git/intent" {
            Some(self.kernel().await?)
        } else {
            None
        };
        crate::git_cf::http::dispatch_internal(&self.state, &self.env, kernel.as_ref(), path, req)
            .await
            .map_err(worker_failure)
    }
    async fn dispatch(&self, req: &mut Request) -> Result<Response, KernelError> {
        let path = req.path();
        if let Some(response) = webhooks::dispatch(self, req).await {
            return response;
        }
        if self.role() == Role::Session
            && path == "/internal/workspace/demote"
            && req.method().as_ref() == "POST"
        {
            let q: SandboxSessionReq = read_json(req).await?;
            let generation = req
                .headers()
                .get("x-nacho-owner-epoch")
                .map_err(worker_failure)?
                .and_then(|s| s.parse().ok());
            self.demote(&q.session_id, Some(&q.session_id), generation)
                .await?;
            return json_response(&json!({"ok":true}), 200);
        }
        if self.role() == Role::Session && path == "/internal/output-ticket" {
            return crate::output_ticket::resolve(&self.state, req);
        }
        if path.starts_with("/internal/orchestration/") {
            return self.dispatch_orchestration_internal(&path, req).await;
        }
        if path.starts_with("/internal/git/") {
            return self.git_route(&path, req).await;
        }
        if inbound::handles(self.role(), &path) {
            return inbound::serve(&self.kernel().await?, req).await;
        }
        if path.starts_with("/internal/github/") {
            return self.github(&path, req).await;
        }
        if let Some(response) = self.dispatch_pool_internal(&path, req).await? {
            return Ok(response);
        }
        if path == alarm::INTERNAL_PATH && req.method().as_ref() == "POST" {
            let cmd = read_json(req).await?;
            return json_response(&self.alarms.apply(cmd).await?, 200);
        }
        if self.role() == Role::Pool
            && let Some(method) = path.strip_prefix("/pool/")
        {
            return self.dispatch_pool_route(method, req).await;
        }
        if is_ui_route(&path) {
            return self.dispatch_ui(&path, req).await;
        }
        self.route_session(&path, req).await
    }

    async fn route_session(&self, path: &str, req: &mut Request) -> Result<Response, KernelError> {
        let Some((session_id, endpoint)) = split_session_path(path) else {
            return json_response(&json!({ "error": NOT_FOUND }), 404);
        };
        self.remember_origin(req);
        if let Some(response) = self.try_fast_session(session_id, endpoint, req).await? {
            return Ok(response);
        }
        let kernel = self.kernel().await?;
        self.dispatch_session(&kernel, session_id, endpoint, req)
            .await
    }

    fn remember_origin(&self, req: &Request) {
        if self.role() != Role::Session {
            return;
        }
        let Ok(Some(raw)) = req.headers().get(PUBLIC_ORIGIN_HEADER) else {
            return;
        };
        let Some(origin) = sanitize_public_origin(&raw) else {
            return;
        };
        if self.origin.set(origin.clone()).is_err() {
            return;
        }
        let sql = self.state.storage().sql();
        let _ = storage_do::ensure_tables(&sql);
        let _ = storage_do::write_rows(&sql, &[("session_meta", "origin", json!(origin))]);
    }

    fn restore_origin(&self) {
        if self.role() != Role::Session || self.origin.get().is_some() {
            return;
        }
        let sql = self.state.storage().sql();
        let _ = storage_do::ensure_tables(&sql);
        if let Ok(Some(origin)) = storage_do::read_kv::<String>(&sql, "session_meta", "origin")
            && let Some(origin) = sanitize_public_origin(&origin)
        {
            let _ = self.origin.set(origin);
        }
    }

    async fn handle_mcp(
        &self,
        kernel: &Kernel,
        session_id: &str,
        req: &mut Request,
    ) -> Result<Response, KernelError> {
        let url = req.url().map_err(worker_failure)?;
        let Some(target) = crate::mcp_route::parse_mcp_target(url.as_str()) else {
            return json_response(&json!({ "error": NOT_FOUND }), 404);
        };
        if target.root != session_id {
            return json_response(&json!({ "error": NOT_FOUND }), 404);
        }
        let logical = match mcp_cf::authorize_and_resolve_mcp(req, kernel, &target).await {
            Ok(id) => id,
            Err((status, message)) => {
                return json_response(&json!({ "error": message }), status);
            }
        };
        let body: Value = read_json(req).await?;
        mcp_cf::handle_mcp(kernel, &logical, body).await
    }

    async fn dispatch_session(
        &self,
        kernel: &Kernel,
        session_id: &str,
        endpoint: &str,
        req: &mut Request,
    ) -> Result<Response, KernelError> {
        match req.method().as_ref() {
            "GET" => {
                self.dispatch_session_get(kernel, session_id, endpoint, req)
                    .await
            }
            "POST" => {
                self.dispatch_session_post(kernel, session_id, endpoint, req)
                    .await
            }
            _ => json_response(&json!({ "error": NOT_FOUND }), 404),
        }
    }

    async fn dispatch_session_get(
        &self,
        kernel: &Kernel,
        session_id: &str,
        endpoint: &str,
        req: &Request,
    ) -> Result<Response, KernelError> {
        match endpoint {
            "status" => self.status(kernel),
            "turn/status" => self.turn_status(kernel, session_id, req).await,
            "workspace" => self.get_workspace(kernel, session_id).await,
            "compute/status" => self.compute_status(kernel, session_id).await,
            "changes" => self.remote_changes(kernel, session_id, req).await,
            "ui" => self.ui_snapshot(kernel, req, false).await,
            "ui/update" => self.session_ui_update(kernel, req).await,
            _ => json_response(&json!({ "error": NOT_FOUND }), 404),
        }
    }

    async fn dispatch_session_post(
        &self,
        kernel: &Kernel,
        session_id: &str,
        endpoint: &str,
        req: &mut Request,
    ) -> Result<Response, KernelError> {
        match endpoint {
            "turn" | "turn/stream" | "resume" | "resume/stream" => {
                self.turns
                    .start_turn(kernel, session_id, endpoint, req)
                    .await
            }
            "attachments" if self.role() == Role::Session => {
                let part: crate::attachment_upload::UploadPart = read_json(req).await?;
                let logical = turns::resolve_logical(kernel, session_id, &part.session_id).await?;
                if logical != part.session_id {
                    return json_response(&json!({"error":"invalid_session"}), 400);
                }
                let owner = self.state.id().to_string();
                let receipt =
                    crate::input_files::stage(&self.env, &owner, &self.state.storage().sql(), part)
                        .await?;
                json_response(&receipt, 200)
            }
            "compute/sleep" => self.compute_sleep(kernel, session_id).await,
            "mcp" => self.handle_mcp(kernel, session_id, req).await,
            "ui/action" => self.ui_action(kernel, req).await,
            service_path if service_path.starts_with("service/") => {
                self.call_service(kernel, service_path, req).await
            }
            _ => json_response(&json!({ "error": NOT_FOUND }), 404),
        }
    }
}

#[cfg(target_arch = "wasm32")]
impl DurableObject for NachoSessionDo {
    fn new(state: State, env: Env) -> Self {
        let role = Self::role_owner(&state, &env);
        let state = Arc::new(state);
        let hub = StreamHub::default();

        let last_turn = Rc::new(std::cell::Cell::new(None));
        let turn_heartbeat = Arc::new(AtomicU64::new(0));
        let alarms = Arc::new(alarm::Owner::new(
            state.as_ref(),
            &env,
            role == Role::Pool,
            turn_heartbeat,
        ));
        let role = Rc::new(std::cell::Cell::new(role));
        let dynamic = Arc::new(crate::plugin_store::DynamicPlugins::new(
            state.clone(),
            env.clone(),
            role.clone(),
            hub.clone(),
        ));
        let turns = turns::TurnHost::new(
            state.clone(),
            env.clone(),
            hub.clone(),
            alarms.clone(),
            dynamic.clone(),
        );
        let origin = Arc::default();
        let automations = Arc::new(
            nacho_automations::AutomationsNativePlugin::new().with_origin(Arc::clone(&origin)),
        );
        Self {
            role,
            dynamic,
            account_ready: Default::default(),
            fast_tables_ready: Default::default(),
            last_turn: last_turn.clone(),

            orchestration_recovered: std::cell::Cell::new(false),
            origin,
            automations,
            kernel: Default::default(),
            exec: Default::default(),
            session_gates: crate::exec_cf::SessionGates::default(),
            boot: Rc::new(LeaseLock::default()),
            alarms,
            resume_inflight: Rc::new(RefCell::new(BTreeSet::new())),
            updates: Rc::new(pool::updates::Coordinator::default()),
            turn_gate: Default::default(),
            ui_push: Rc::new(ui_ws::PushGate::new()),
            hub,
            turns,
            state,
            env,
        }
    }

    async fn websocket_message(
        &self,
        ws: worker::WebSocket,
        message: worker::WebSocketIncomingMessage,
    ) -> worker::Result<()> {
        match self.role() {
            Role::Account => {
                account::relay::on_message(self.state.as_ref(), &self.env, ws, message);
            }
            Role::Ui => self.ui_ws_message(ws, message).await,
            _ => {}
        }
        Ok(())
    }

    async fn websocket_close(
        &self,
        ws: worker::WebSocket,
        code: usize,
        reason: String,
        _was_clean: bool,
    ) -> worker::Result<()> {
        if self.role() == Role::Account {
            account::relay::on_close(&ws);
        }
        let _ = ws.close(Some(code as u16), Some(reason));
        Ok(())
    }

    async fn websocket_error(
        &self,
        ws: worker::WebSocket,
        _error: worker::Error,
    ) -> worker::Result<()> {
        if self.role() == Role::Account {
            account::relay::on_close(&ws);
        }
        Ok(())
    }

    async fn alarm(&self) -> worker::Result<Response> {
        if self.role() == Role::Account {
            return Response::empty();
        }
        let now = js_sys::Date::now() as u64;
        let sql = self.state.storage().sql();
        if self.role() == Role::Pool {
            self.turn_gate
                .restore(sql.clone())
                .map_err(|e| worker::Error::RustError(e.to_string()))?;
        }
        let idle = crate::deadline::within(alarm::ALARM_BUDGET_MS / 2, self.demote_idle()).await;
        if !matches!(idle, Some(Ok(()))) {
            worker::console_warn!("Idle workspace maintenance deferred");
        }
        let elapsed = (js_sys::Date::now() as u64).saturating_sub(now);
        let remaining = alarm::ALARM_BUDGET_MS.saturating_sub(elapsed);
        let updates = self.updates.clone();
        let role = self.role();
        let outcome = self
            .alarms
            .fire_with_idle_hook(remaining, |vm| {
                if role == Role::Pool {
                    updates.idle_action_for_vm(&sql, vm, now)
                } else {
                    alarm::IdleAction::Hold
                }
            })
            .await
            .map_err(|e| worker::Error::RustError(e.to_string()))?;
        self.fire_updates(sql.clone(), outcome.timers, now).await?;
        if role == Role::Pool && outcome.idle_maintenance {
            self.spawn_pool_maintenance(sql, now).await?;
        }
        Response::empty()
    }
    async fn fetch(&self, mut req: Request) -> worker::Result<Response> {
        if self.role() == Role::Account {
            return account::dispatch(
                self.state.as_ref(),
                &self.env,
                &mut req,
                &self.account_ready,
            )
            .await;
        }
        if self.role() == Role::Pool
            && self
                .turn_gate
                .restore(self.state.storage().sql())
                .map_err(|e| worker::Error::RustError(e.to_string()))?
        {
            let ctx = self.update_context();
            self.state.wait_until(async move {
                let _ = ctx.reconcile(true).await;
            });
        }
        let path = req.path();
        if path.starts_with(crate::plugin_proxy::PREFIX) {
            return self.plugin_request(&mut req).await;
        }
        if path.starts_with("/internal/channels/")
            || self.role() == Role::Zone
            || path == "/internal/notify/channels-updated"
        {
            return match self.channel_request(&mut req).await {
                Ok(response) => Ok(response),
                Err(error) => crate::peer_threads::error_json(error)
                    .map_err(|e| worker::Error::RustError(e.to_string())),
            };
        }
        match self.dispatch(&mut req).await {
            Ok(response) => Ok(response),
            Err(error) => error_response(&error, (self.role() == Role::Pool).then_some(&self.env)),
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn record_resume_timers(
    sql: &worker::SqlStorage,
    timers: &[ScheduleTimerReq],
    now: u64,
) -> Result<Vec<(String, Value)>, nacho_kernel::KernelError> {
    approval_resume::ensure_table(sql)?;
    for timer in timers {
        if approval_resume::is_recovery(&timer.payload) {
            continue;
        }
        if let (Some(session_id), Some(payload)) = (
            approval_resume::session_id(&timer.payload),
            approval_resume::intent_for_timer(&timer.topic, &timer.payload),
        ) {
            approval_resume::save_intent(sql, &session_id, &payload, now as i64)?;
        }
    }
    approval_resume::load_intents(sql)
}

#[cfg(target_arch = "wasm32")]
struct ResumeTask {
    kernel: Kernel,
    turns: turns::TurnHost,
    sql: worker::SqlStorage,
    session_id: String,
    payload: Value,
    alarms: Arc<alarm::Owner>,
    inflight: Rc<RefCell<BTreeSet<String>>>,
}

#[cfg(target_arch = "wasm32")]
impl NachoSessionDo {
    async fn spawn_resume_tasks(
        &self,
        kernel: Kernel,
        sql: worker::SqlStorage,
        intents: Vec<(String, Value)>,
    ) {
        let durable_loop_active = kernel.status().plugins.iter().any(|plugin| {
            plugin.id == approval_resume::OWNER && plugin.state == nacho_kernel::PluginState::Active
        });
        for (session_id, payload) in intents {
            if !durable_loop_active {
                approval_resume::remove_intent(&sql, &session_id);
                continue;
            }
            if self.resume_inflight.borrow().contains(&session_id) {
                continue;
            }
            self.resume_inflight.borrow_mut().insert(session_id.clone());
            let watchdog = ScheduleTimerReq {
                timer_id: Some(approval_resume::watchdog_timer_id(&session_id)),
                delay_ms: approval_resume::watchdog_delay_ms(),
                topic: approval_resume::TOPIC.to_owned(),
                payload: approval_resume::watchdog_payload(&payload),
                owner_plugin_id: approval_resume::OWNER.to_owned(),
            };
            let _ = self.alarms.schedule_detached(watchdog).await;
            let task = ResumeTask {
                kernel: kernel.clone(),
                turns: self.turns.clone(),
                sql: sql.clone(),
                session_id,
                payload,
                alarms: self.alarms.clone(),
                inflight: self.resume_inflight.clone(),
            };
            self.state.wait_until(async move {
                process_approval_resume(task).await;
            });
        }
    }

    async fn spawn_pool_maintenance(
        &self,
        sql: worker::SqlStorage,
        now: u64,
    ) -> worker::Result<()> {
        self.updates.mark_idle_started(&sql, now);
        let kernel = self
            .load_kernel(true)
            .await
            .map_err(|e| worker::Error::RustError(e.to_string()))?;
        let ctx = pool::updates::MaintenanceContext {
            kernel,
            env: self.env.clone(),
            sql,
            alarms: self.alarms.clone(),
            turn_gate: self.turn_gate.clone(),
            last_turn: self.last_turn.clone(),
        };
        let updates = self.updates.clone();
        self.state.wait_until(async move {
            updates.run_idle_maintenance(ctx).await;
        });
        Ok(())
    }
}

#[cfg(target_arch = "wasm32")]
async fn process_approval_resume(task: ResumeTask) {
    let ResumeTask {
        kernel,
        turns,
        sql,
        session_id,
        payload,
        alarms,
        inflight,
    } = task;
    let method = approval_resume::resume_method(&payload);
    let turn_payload = approval_resume::turn_payload(&payload);
    let result = match Payload::json(&turn_payload) {
        Ok(turn_payload) => {
            turns
                .run_claimed(
                    &kernel,
                    turns::ScheduledTurn {
                        session_id: session_id.clone(),
                        method,
                        payload: turn_payload,
                    },
                )
                .await
        }
        Err(error) => Err(error),
    };
    match result {
        Ok(_) => approval_resume::remove_intent(&sql, &session_id),
        Err(error) if approval_resume::is_busy_error(&error) => {
            let retry = ScheduleTimerReq {
                timer_id: Some(approval_resume::retry_timer_id(&session_id)),
                delay_ms: approval_resume::busy_retry_delay_ms(),
                topic: approval_resume::TOPIC.to_owned(),
                payload,
                owner_plugin_id: approval_resume::OWNER.to_owned(),
            };
            let _ = alarms.schedule_detached(retry).await;
        }
        Err(_) => approval_resume::remove_intent(&sql, &session_id),
    }
    inflight.borrow_mut().remove(&session_id);
}

#[cfg(target_arch = "wasm32")]
async fn emit_alarm_timer(kernel: &Kernel, timer: ScheduleTimerReq) {
    let active = kernel.status().plugins.into_iter().any(|plugin| {
        plugin.id == timer.owner_plugin_id && plugin.state == nacho_kernel::PluginState::Active
    });
    if active && let Ok(data) = Payload::json(&timer.payload) {
        let _ = kernel.emit(&timer.topic, data).await;
    }
}

#[cfg(target_arch = "wasm32")]
async fn run_alarm_timers(kernel: Kernel, timers: Vec<ScheduleTimerReq>) {
    let _ = crate::deadline::within(alarm::ALARM_BUDGET_MS, async {
        if timers
            .iter()
            .any(|t| t.owner_plugin_id == "nacho.automations")
        {
            hydrate_session_providers(&kernel).await;
        }
        for timer in timers {
            emit_alarm_timer(&kernel, timer).await;
        }
    })
    .await;
}

#[cfg(target_arch = "wasm32")]
pub(crate) async fn hydrate_session_providers(kernel: &Kernel) {
    let acp_payload = Payload::json(&json!({"cached_only":false}));
    let overlay_payload = Payload::json(&json!({"force":false}));
    let (Ok(acp_payload), Ok(overlay_payload)) = (acp_payload, overlay_payload) else {
        return;
    };
    let acp = crate::deadline::within(
        10_000,
        kernel.call_service(services::ACP_REMOTE, "list", acp_payload),
    );
    let overlay = crate::deadline::within(
        10_000,
        kernel.call_service(
            services::STORAGE,
            "providers_overlay_refresh",
            overlay_payload,
        ),
    );
    let _ = futures_util::future::join(acp, overlay).await;
}

#[cfg(target_arch = "wasm32")]
async fn recover_orchestration(kernel: &Kernel) {
    let Ok(payload) = Payload::json(&json!({})) else {
        return;
    };
    let Ok(out) = kernel
        .call_service(services::ORCHESTRATION, "list_tasks", payload)
        .await
    else {
        return;
    };
    let Ok(value) = out.parse_json::<Value>() else {
        return;
    };
    let has_tasks = value["tasks"]
        .as_array()
        .is_some_and(|tasks| !tasks.is_empty());
    if has_tasks {
        let _ = kernel
            .call_service(services::ORCHESTRATION, "recover_pending", Payload::empty())
            .await;
    }
}

#[cfg(target_arch = "wasm32")]
async fn clear_stale_loop_status(kernel: &Kernel, session_id: &str) {
    let req = KvPutReq {
        namespace: "loop_status".to_owned(),
        key: session_id.to_owned(),
        value: json!({
            "running": false,
            "step": 0,
            "detail": Value::Null,
        }),
    };
    if let Ok(payload) = Payload::json(&req) {
        let _ = kernel
            .call_service(services::STORAGE, "kv_put", payload)
            .await;
    }
}

