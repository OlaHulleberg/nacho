use std::collections::BTreeMap;
#[cfg(target_arch = "wasm32")]
use std::cell::RefCell;
#[cfg(target_arch = "wasm32")]
use std::collections::BTreeSet;
#[cfg(target_arch = "wasm32")]
use std::rc::Rc;
#[cfg(target_arch = "wasm32")]
use std::sync::Arc;
#[cfg(target_arch = "wasm32")]
use std::sync::atomic::{AtomicU64, Ordering};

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
use nacho_contracts::services;
#[cfg(test)]
use nacho_contracts::session::{GetEventsReq, GetSessionReq, GetSessionRes, ListSessionsRes};
#[cfg(target_arch = "wasm32")]
use nacho_contracts::storage::KvPutReq;
#[cfg(target_arch = "wasm32")]
use nacho_contracts::timer::ScheduleTimerReq;
#[cfg(target_arch = "wasm32")]
use nacho_contracts::tools::{TurnStatusReq, TurnStatusRes};
use nacho_contracts::workspace::{SnapshotReq, SnapshotRes};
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
mod webhooks;
#[cfg(any(test, target_arch = "wasm32"))]
mod fast_sql;
#[cfg(target_arch = "wasm32")]
pub(crate) mod turns;
#[cfg(target_arch = "wasm32")]
use boot::Role;

#[cfg(target_arch = "wasm32")]
pub(crate) const SESSION_BINDING: &str = "NACHO_SESSION";
#[cfg(target_arch = "wasm32")]
const NOT_FOUND: &str = "not_found";
#[cfg(target_arch = "wasm32")]
const UI_OBJECT: &str = "ui";
#[cfg(target_arch = "wasm32")]
const WORKER_API_VERSION: u32 = 6;
#[cfg(target_arch = "wasm32")]
const SSE_KEEPALIVE_SECS: u64 = 15;
#[cfg(target_arch = "wasm32")]
pub(crate) const PUBLIC_ORIGIN_HEADER: &str = "x-nacho-public-origin";

pub(crate) struct EventPoll {
    pub session_id: String,
    pub child: Option<String>,
    pub after_seq: u64,
    pub limit: Option<usize>,
    pub may_have_children: bool,
}

pub(crate) struct ChangesContext<'a> {
    pub session_id: &'a str,
    pub receipt_revision: Option<&'a str>,
    pub clean_revision: Option<&'a str>,
    pub vfs_empty: bool,
}

#[cfg(test)]
pub(crate) async fn load_events_page(
    kernel: &Kernel,
    poll: EventPoll,
) -> Result<(u16, Value), KernelError> {
    if let Some(child_id) = poll.child {
        let req = GetSessionReq {
            id: child_id.clone(),
        };
        let out = kernel
            .call_service(services::SESSION, "get_session", Payload::json(&req)?)
            .await?;
        let found: GetSessionRes = out.parse_json()?;
        if found.session.is_none_or(|meta| !meta.is_subagent()) {
            return Ok((404, json!({"error": "unknown_child"})));
        }
        let events = GetEventsReq {
            session_id: child_id,
            after_seq: poll.after_seq,
            limit: poll.limit,
        };
        let page = kernel
            .call_service(services::SESSION, "get_events", Payload::json(&events)?)
            .await?
            .parse_json()?;
        return Ok((200, page));
    }
    let events = GetEventsReq {
        session_id: poll.session_id.clone(),
        after_seq: poll.after_seq,
        limit: poll.limit,
    };
    let mut page: Value = kernel
        .call_service(services::SESSION, "get_events", Payload::json(&events)?)
        .await?
        .parse_json()?;
    let full_page = poll
        .limit
        .is_some_and(|max| page["events"].as_array().is_some_and(|items| items.len() >= max));
    if poll.may_have_children && !full_page {
        let sessions: ListSessionsRes = kernel
            .call_service(services::SESSION, "list_sessions", Payload::empty())
            .await?
            .parse_json()?;
        let children: Vec<_> = sessions
            .sessions
            .into_iter()
            .filter(|s| s.is_subagent())
            .collect();
        if !children.is_empty() {
            page["children"] = json!(children);
        }
    }
    Ok((200, page))
}

pub(crate) fn sandbox_has_no_dirty_paths(payload: &Value) -> bool {
    if payload.is_null() {
        return true;
    }
    let files_empty = payload
        .get("files")
        .and_then(Value::as_object)
        .is_some_and(serde_json::Map::is_empty);
    let deleted_empty = payload
        .get("deleted_files")
        .and_then(Value::as_array)
        .is_some_and(Vec::is_empty);
    files_empty && deleted_empty
}

pub(crate) fn can_skip_workspace_diff(
    sandbox_payload: &Value,
    ctx: &ChangesContext<'_>,
) -> Option<String> {
    if !sandbox_has_no_dirty_paths(sandbox_payload) {
        return None;
    }
    match ctx.receipt_revision {
        Some(rev) if !rev.is_empty() && ctx.clean_revision == Some(rev) => Some(rev.to_owned()),
        None if ctx.vfs_empty => Some(String::new()),
        _ => None,
    }
}

pub(crate) fn fast_clean_changes(mut payload: Value, revision: &str) -> Value {
    if payload.is_null() {
        payload = json!({
            "source": "isolate_vfs",
            "files": {},
            "deleted_files": [],
            "diffs": {},
            "status": nacho_contracts::projects::GitStatusRes::default()
        });
    } else {
        payload["files"] = json!({});
        payload["deleted_files"] = json!([]);
    }
    payload["conflicts"] = json!([]);
    payload["revision"] = json!(revision);
    payload
}

fn changes_are_empty(changes: &Value) -> bool {
    let files_empty = changes
        .get("files")
        .and_then(Value::as_object)
        .is_some_and(serde_json::Map::is_empty);
    let deleted_empty = changes
        .get("deleted_files")
        .and_then(Value::as_array)
        .is_some_and(Vec::is_empty);
    let conflicts_empty = changes
        .get("conflicts")
        .and_then(Value::as_array)
        .is_some_and(Vec::is_empty);
    files_empty && deleted_empty && conflicts_empty
}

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

pub(crate) async fn resolve_remote_changes_with<F>(
    kernel: &Kernel,
    sandbox_payload: Value,
    ctx: &ChangesContext<'_>,
    diff: F,
) -> Result<(Value, bool), KernelError>
where
    F: FnOnce(BTreeMap<String, String>, Value) -> Result<Value, KernelError>,
{
    if let Some(revision) = can_skip_workspace_diff(&sandbox_payload, ctx) {
        return Ok((fast_clean_changes(sandbox_payload, &revision), false));
    }
    let snapshot_req = SnapshotReq {
        session_id: ctx.session_id.to_owned(),
    };
    let out = kernel
        .call_service(
            services::WORKSPACE,
            "snapshot",
            Payload::json(&snapshot_req)?,
        )
        .await?;
    let snap: SnapshotRes = out.parse_json()?;
    let sandbox_clean = sandbox_has_no_dirty_paths(&sandbox_payload);
    let changes = diff(snap.files, sandbox_payload)?;
    let became_clean = sandbox_clean
        && ctx.receipt_revision.is_some_and(|r| !r.is_empty())
        && changes_are_empty(&changes);
    Ok((changes, became_clean))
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
fn install_vfs_tracker(sql: &SqlStorage) -> bool {
    let statements = [
        "CREATE TABLE IF NOT EXISTS vfs_clean_state (session_id TEXT PRIMARY KEY, revision TEXT NOT NULL)",
        "CREATE TRIGGER IF NOT EXISTS vfs_dirty_on_insert AFTER INSERT ON kv WHEN NEW.namespace LIKE 'vfs:%' BEGIN DELETE FROM vfs_clean_state WHERE session_id = substr(NEW.namespace, 5); END",
        "CREATE TRIGGER IF NOT EXISTS vfs_dirty_on_update AFTER UPDATE ON kv WHEN NEW.namespace LIKE 'vfs:%' BEGIN DELETE FROM vfs_clean_state WHERE session_id = substr(NEW.namespace, 5); END",
        "CREATE TRIGGER IF NOT EXISTS vfs_dirty_on_delete AFTER DELETE ON kv WHEN OLD.namespace LIKE 'vfs:%' BEGIN DELETE FROM vfs_clean_state WHERE session_id = substr(OLD.namespace, 5); END",
    ];
    statements
        .iter()
        .all(|stmt| sql.exec(stmt, Vec::new()).is_ok())
}

#[cfg(target_arch = "wasm32")]
fn clean_vfs_revision(sql: &SqlStorage, session_id: &str) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct RevRow {
        revision: String,
    }
    sql.exec(
        "SELECT revision FROM vfs_clean_state WHERE session_id = ? LIMIT 1",
        vec![session_id.into()],
    )
    .and_then(|cursor| cursor.to_array::<RevRow>())
    .ok()
    .and_then(|mut rows| rows.pop().map(|row| row.revision))
}

#[cfg(target_arch = "wasm32")]
fn mark_vfs_clean(sql: &SqlStorage, session_id: &str, revision: &str) {
    let _ = sql.exec(
        "INSERT INTO vfs_clean_state (session_id, revision) VALUES (?, ?) ON CONFLICT (session_id) DO UPDATE SET revision = excluded.revision",
        vec![session_id.into(), revision.into()],
    );
}

#[cfg(target_arch = "wasm32")]
fn vfs_is_empty(sql: &SqlStorage, session_id: &str) -> bool {
    #[derive(serde::Deserialize)]
    struct FoundRow {
        #[serde(rename = "found")]
        _found: i64,
    }
    let ns = format!("vfs:{session_id}");
    sql.exec(
        "SELECT 1 AS found FROM kv WHERE namespace = ? LIMIT 1",
        vec![ns.into()],
    )
    .and_then(|cursor| cursor.to_array::<FoundRow>())
    .is_ok_and(|rows| rows.is_empty())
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
fn error_response(error: &KernelError, pool_env: Option<&Env>) -> worker::Result<Response> {
    let status = match error {
        KernelError::ServiceNotFound(_) | KernelError::PluginNotFound(_) => 404,
        KernelError::Plugin { code, .. } if code == "file_expired" => 410,
        KernelError::Plugin { code, .. } if code == "file_unavailable" => 404,
        _ => 500,
    };
    let body = match pool_env {
        Some(env) => pool::error::response(error, |s| pool::error::sanitize(env, s)),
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
    let authorized_device = req
        .headers()
        .get("x-nacho-device-id")?
        .is_some();
    if !authorized_device || !path.starts_with("/sessions/") || path.ends_with("/mcp") {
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
    matches!(path, "/ui" | "/ui/action" | "/ui/integrations/github")
}

#[cfg(target_arch = "wasm32")]
fn object_name(path: &str) -> Option<&str> {
    if path.starts_with("/sync/") {
        return Some(account::edge::OBJECT);
    }
    if is_ui_path(path) {
        return Some(UI_OBJECT);
    }
    if path.starts_with("/pool/") {
        return Some(sandbox_cf::SANDBOX_POOL_OBJECT);
    }
    let (id, endpoint) = split_session_path(path)?;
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
    if path.starts_with("/internal/") {
        return not_found_response();
    }
    req.headers_mut()?.delete(PUBLIC_ORIGIN_HEADER)?;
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
                "account_sync_v1", "account_watch_v1", "turn_watch_v1",
                "cloud_updates_v1", "git_smart_http_v1", "cloud_decisions_v1",
                "integration_settings_v1"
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
    let response = stub.fetch_with_request(req).await?;
    if path == "/sync/devices/revoke" {
        account::edge::invalidate();
    }
    Ok(response)
}

#[cfg(target_arch = "wasm32")]
#[durable_object]
pub struct NachoSessionDo {
    role: Role,
    account_ready: std::cell::Cell<bool>,
    fast_tables_ready: std::cell::Cell<bool>,
    last_turn: Rc<std::cell::Cell<Option<u64>>>,
    turn_heartbeat: Arc<AtomicU64>,
    vfs_tracker_ready: std::cell::Cell<bool>,
    origin: Arc<std::sync::OnceLock<String>>,
    automations: Arc<nacho_automations::AutomationsNativePlugin>,
    kernel: std::cell::OnceCell<Kernel>,
    boot: LeaseLock,
    alarms: Arc<alarm::Owner>,
    resume_inflight: Rc<RefCell<BTreeSet<String>>>,
    updates: Rc<pool::updates::Coordinator>,
    hub: StreamHub,
    turns: turns::TurnHost,
    state: Arc<State>,
    env: Env,
}

#[cfg(target_arch = "wasm32")]
async fn bind_repo_id(
    env: &Env,
    body: &crate::workspace::Commit,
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
    let id = value["id"]
        .as_u64()
        .ok_or_else(|| KernelError::plugin("github_repo_identity_invalid", "Invalid repository identity."))?;
    let full_name = value["full_name"]
        .as_str()
        .ok_or_else(|| KernelError::plugin("github_repo_identity_invalid", "Invalid repository identity."))?;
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
    fn ensure_fast_tables(&self, sql: &SqlStorage) -> Result<(), KernelError> {
        if !self.fast_tables_ready.get() {
            storage_do::ensure_tables(sql)?;
            self.fast_tables_ready.set(true);
        }
        Ok(())
    }

    fn ensure_vfs_tracker(&self, sql: &SqlStorage) -> bool {
        if self.vfs_tracker_ready.get() {
            return true;
        }
        let installed = install_vfs_tracker(sql);
        if installed {
            self.vfs_tracker_ready.set(true);
        }
        installed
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
        value["role"] = json!(self.role);
        json_response(&value, 200)
    }

    fn index_thread(&self, id: &str, deleted: bool) {
        if self.role == Role::Session {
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
        let value: Value = input.parse_json()?;
        if pool::blocked(service, method, &value, self.role == Role::Pool) {
            return json_response(&json!({"error":"use_pool_management"}), 403);
        }
        if self.role == Role::Session
            && service == services::ORCHESTRATION
            && matches!(
                method,
                "orchestrator_capabilities" | "delegate_task" | "launch_thread" | "send_to_thread"
            )
        {
            hydrate_session_providers(kernel).await;
        }
        if self.role == Role::Pool
            && service == services::SANDBOXES
            && method == "record_usage"
            && value.get("operation_id").is_some()
        {
            return pool::usage_request(kernel, self.state.as_ref(), value);
        }
        let target = match (service, method) {
            (services::SESSION, "create_session" | "set_title" | "set_archived" | "delete_session") => {
                Some("id")
            }
            (services::LOOP, "run_turn" | "resume") => Some("session_id"),
            _ => None,
        };
        let id = target.and_then(|key| value[key].as_str().map(str::to_owned));
        drop(value);
        let output = kernel.call_service(service, method, input).await?;
        if let Some(id) = id {
            self.index_thread(&id, method == "delete_session");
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
        let poll = EventPoll {
            session_id: session_id.to_owned(),
            child,
            after_seq: query_u64(&url, "after_seq"),
            limit: query_usize(&url, "limit"),
            may_have_children,
        };
        let (status, page) = fast_sql::events_page(&sql, poll)?;
        json_response(&page, status)
    }

    async fn commit_workspace(
        &self,
        session_id: &str,
        req: &mut Request,
    ) -> Result<Response, KernelError> {
        let sql = self.state.storage().sql();
        self.ensure_fast_tables(&sql)?;
        let body: crate::workspace::Commit = read_json(req).await?;
        let repo_id = match bind_repo_id(&self.env, &body).await {
            Ok(id) => id,
            Err(err) => return json_response(&json!({"error": err.to_string()}), 409),
        };
        let tracker_ready = self.ensure_vfs_tracker(&sql);
        let previous_rev = workspace_commit::receipt(&sql, session_id)?
            .map(|r| r.revision)
            .filter(|r| !r.is_empty());
        let clean_before = tracker_ready
            && match previous_rev.as_deref() {
                Some(rev) => clean_vfs_revision(&sql, session_id).as_deref() == Some(rev),
                None => vfs_is_empty(&sql, session_id),
            };
        match workspace_commit::commit(self.state.as_ref(), session_id, body, repo_id) {
            Ok(ack) => {
                if clean_before
                    && let Some(rev) =
                        ack["committed"]["revision"].as_str().filter(|s| !s.is_empty())
                    && previous_rev.as_deref() != Some(rev)
                {
                    mark_vfs_clean(&sql, session_id, rev);
                }
                json_response(&ack, 200)
            }
            Err(err) => json_response(&json!({"error": err.to_string()}), 409),
        }
    }

    async fn try_fast_session(
        &self,
        session_id: &str,
        endpoint: &str,
        req: &mut Request,
    ) -> Result<Option<Response>, KernelError> {
        match (req.method().as_ref(), endpoint) {
            ("GET", "turn/stream") => Ok(Some(turns::sse_response(self.hub.attach(session_id))?)),
            ("GET", "events") => Ok(Some(self.fast_events(session_id, req)?)),
            ("GET", "turn/status") => {
                let url = req.url().map_err(worker_failure)?;
                let has_child = query_str(&url, "child").is_some()
                    || query_str(&url, "session_id").is_some();
                if has_child || self.hub.is_root_session(session_id) {
                    return Ok(None);
                }
                let sql = self.state.storage().sql();
                self.ensure_fast_tables(&sql)?;
                let status = fast_sql::idle_turn_status(&sql, session_id)?;
                Ok(Some(json_response(&status, 200)?))
            }
            ("GET", "workspace/manifest") => {
                let sql = self.state.storage().sql();
                self.ensure_fast_tables(&sql)?;
                let head = workspace_commit::head(&sql, session_id)?;
                Ok(Some(json_response(&head, 200)?))
            }
            ("POST", "workspace/batch") => {
                let sql = self.state.storage().sql();
                self.ensure_fast_tables(&sql)?;
                let batch = read_json(req).await?;
                let ack = workspace_commit::stage(&sql, session_id, batch)?;
                Ok(Some(json_response(&ack, 200)?))
            }
            ("POST", "workspace/commit") => {
                Ok(Some(self.commit_workspace(session_id, req).await?))
            }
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
        let status = container_cf::status(&self.env, session_id).await;
        json_response(&status, 200)
    }

    async fn compute_sleep(
        &self,
        kernel: &Kernel,
        session_id: &str,
    ) -> Result<Response, KernelError> {
        let req = SandboxSessionReq {
            session_id: session_id.to_owned(),
        };
        if let Ok(out) = kernel
            .call_service(services::SANDBOXES, "sleep_compute", Payload::json(&req)?)
            .await
        {
            return payload_response(out);
        }
        match container_cf::sleep(&self.env, session_id).await {
            Ok(status) => json_response(&status, 200),
            Err(err) => json_response(&json!({ "error": err }), 400),
        }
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
        let mut val = out.parse_json::<Value>()?;
        if val.is_null()
            && let Ok(Some(changes)) = container_cf::fetch_changes(&self.env, session_id).await
        {
            val = changes;
        }
        if let Some(projected) = project_changes_view(&val, view.as_deref(), path.as_deref()) {
            return json_response(&projected, 200);
        }
        let sql = self.state.storage().sql();
        let tracker_ready = self.ensure_vfs_tracker(&sql);
        let receipt = workspace_commit::receipt(&sql, session_id)?;
        let receipt_rev = receipt.as_ref().map(|r| r.revision.clone());
        let clean_rev = if tracker_ready {
            clean_vfs_revision(&sql, session_id)
        } else {
            None
        };
        let vfs_empty = receipt.is_none() && vfs_is_empty(&sql, session_id);
        let ctx = ChangesContext {
            session_id,
            receipt_revision: receipt_rev.as_deref(),
            clean_revision: clean_rev.as_deref(),
            vfs_empty,
        };
        let (changes, became_clean) =
            resolve_remote_changes_with(kernel, val, &ctx, |files, payload| {
                workspace_commit::changes(receipt, files, payload)
            })
            .await?;
        if tracker_ready
            && became_clean
            && let Some(rev) = receipt_rev.as_deref()
        {
            mark_vfs_clean(&sql, session_id, rev);
        }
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
            .call_service(
                services::WORKSPACE,
                "snapshot",
                Payload::json(&snapshot)?,
            )
            .await?;
        payload_response(output)
    }

    async fn ui_snapshot(&self, kernel: &Kernel) -> Result<Response, KernelError> {
        let output = kernel
            .call_service(services::UI, "get_snapshot", Payload::empty())
            .await?;
        payload_response(output)
    }

    async fn session_ui_snapshot(&self, kernel: &Kernel) -> Result<Response, KernelError> {
        let input = Payload::json(&json!({ "include_surfaces": false }))?;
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
        let input = Payload::json(&json!({
            "since_version": (since > 0).then_some(since),
            "include_surfaces": false,
        }))?;
        let output = kernel
            .call_service(services::UI, "get_update", input)
            .await?;
        payload_response(output)
    }

    async fn ui_action(
        &self,
        kernel: &Kernel,
        req: &mut Request,
    ) -> Result<Response, KernelError> {
        let input = body_payload(req).await?;
        let output = kernel
            .call_service(services::UI, "dispatch_action", input)
            .await?;
        payload_response(output)
    }

    async fn dispatch_ui(&self, path: &str, req: &mut Request) -> Result<Response, KernelError> {
        if self.role != Role::Ui {
            return json_response(&json!({ "error": NOT_FOUND }), 404);
        }
        let kernel = self.kernel().await?;
        match (req.method().as_ref(), path) {
            ("GET", "/ui") => self.ui_snapshot(&kernel).await,
            ("POST", "/ui/action") => self.ui_action(&kernel, req).await,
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

    async fn dispatch_pool_internal(
        &self,
        path: &str,
        req: &mut Request,
    ) -> Result<Option<Response>, KernelError> {
        if self.role != Role::Pool {
            return Ok(None);
        }
        match (req.method().as_ref(), path) {
            ("POST", "/internal/setup") => {
                let setup = pool::setup(&self.kernel().await?).await?;
                return json_response(&setup, 200).map(Some);
            }
            ("POST", "/internal/turn-heartbeat") => {
                let now = js_sys::Date::now() as u64;
                self.last_turn.set(Some(now));
                self.turn_heartbeat.store(now, Ordering::Relaxed);
                return json_response(&true, 200).map(Some);
            }
            ("GET", "/pool/busy") => {
                let leases = self.alarms.busy().await?;
                let busy = leases
                    || self.updates.is_busy()
                    || crate::busy::recent(self.last_turn.get(), js_sys::Date::now() as u64);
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
        if self.role != Role::Session {
            return not_found_response().map_err(worker_failure);
        }
        self.remember_origin(req);
        let kernel = self.kernel().await?;
        let ctx = crate::peer_threads::InternalContext {
            state: &self.state,
            env: &self.env,
            kernel: &kernel,
            turns: &self.turns,
        };
        crate::peer_threads::dispatch_internal(&ctx, path, req).await
    }

    async fn dispatch(&self, req: &mut Request) -> Result<Response, KernelError> {
        let path = req.path();
        if let Some(response) = webhooks::dispatch(self, req).await {
            return response;
        }
        if path == "/internal/output-ticket" && self.role == Role::Session {
            return crate::output_ticket::resolve(&self.state, req);
        }
        if path.starts_with("/internal/orchestration/") {
            return self.dispatch_orchestration_internal(&path, req).await;
        }
        if path.starts_with("/internal/git/") {
            if self.role != Role::Session {
                return not_found_response().map_err(worker_failure);
            }
            let kernel = if path == "/internal/git/intent" {
                Some(self.kernel().await?)
            } else {
                None
            };
            return crate::git_cf::http::dispatch_internal(
                &self.state,
                &self.env,
                kernel.as_ref(),
                &path,
                req,
            )
            .await
            .map_err(worker_failure);
        }
        if path.starts_with("/internal/github/") {
            if self.role != Role::Ui {
                return not_found_response().map_err(worker_failure);
            }
            let kernel = self.kernel().await?;
            return crate::github_authority::http::dispatch_internal(
                &self.state,
                &self.env,
                &kernel,
                &path,
                req,
            )
            .await;
        }
        if let Some(response) = self.dispatch_pool_internal(&path, req).await? {
            return Ok(response);
        }
        if path == alarm::INTERNAL_PATH && req.method().as_ref() == "POST" {
            let cmd = read_json(req).await?;
            return json_response(&self.alarms.apply(cmd).await?, 200);
        }
        if self.role == Role::Pool && let Some(method) = path.strip_prefix("/pool/") {
            return self.dispatch_pool_route(method, req).await;
        }
        if is_ui_path(&path) {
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
        if self.role != Role::Session {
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
        if self.role != Role::Session || self.origin.get().is_some() {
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
            "ui" => self.session_ui_snapshot(kernel).await,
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
                self.turns.start_turn(kernel, session_id, endpoint, req).await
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
        let role = Role::of(&state, &env);
        if role == Role::Account
            && let Ok(pair) = worker::worker_sys::WebSocketRequestResponsePair::new("ping", "pong")
        {
            state.set_websocket_auto_response(&pair);
        }
        let state = Arc::new(state);
        let hub = StreamHub::default();
        let turns = turns::TurnHost::new(state.clone(), env.clone(), hub.clone());
        let last_turn = Rc::new(std::cell::Cell::new(None));
        let turn_heartbeat = Arc::new(AtomicU64::new(0));
        let origin = Arc::default();
        let automations = Arc::new(
            nacho_automations::AutomationsNativePlugin::new().with_origin(Arc::clone(&origin)),
        );
        Self {
            role,
            account_ready: Default::default(),
            fast_tables_ready: Default::default(),
            last_turn: last_turn.clone(),
            turn_heartbeat: turn_heartbeat.clone(),
            vfs_tracker_ready: std::cell::Cell::new(false),
            origin,
            automations,
            kernel: std::cell::OnceCell::new(),
            boot: LeaseLock::default(),
            alarms: Arc::new(alarm::Owner::new(
                state.as_ref(),
                &env,
                role == Role::Pool,
                turn_heartbeat,
            )),
            resume_inflight: Rc::new(RefCell::new(BTreeSet::new())),
            updates: Rc::new(pool::updates::Coordinator::default()),
            hub,
            turns,
            state,
            env,
        }
    }

    async fn websocket_message(
        &self,
        _ws: worker::WebSocket,
        _message: worker::WebSocketIncomingMessage,
    ) -> worker::Result<()> {
        Ok(())
    }

    async fn websocket_close(
        &self,
        ws: worker::WebSocket,
        code: usize,
        reason: String,
        _was_clean: bool,
    ) -> worker::Result<()> {
        let _ = ws.close(Some(code as u16), Some(reason));
        Ok(())
    }

    async fn websocket_error(
        &self,
        _ws: worker::WebSocket,
        _error: worker::Error,
    ) -> worker::Result<()> {
        Ok(())
    }

    async fn alarm(&self) -> worker::Result<Response> {
        if self.role == Role::Account {
            return Response::empty();
        }
        let now = js_sys::Date::now() as u64;
        let sql = self.state.storage().sql();
        let updates = self.updates.clone();
        let role = self.role;
        let outcome = self
            .alarms
            .fire_with_idle_hook(|vm| {
                if role == Role::Pool {
                    updates.idle_action_for_vm(&sql, vm, now)
                } else {
                    alarm::IdleAction::Stop
                }
            })
            .await
            .map_err(|e| worker::Error::RustError(e.to_string()))?;
        let (resume_timers, timers) = if role == Role::Session {
            outcome
                .timers
                .into_iter()
                .partition(|timer| approval_resume::is_resume_timer(&timer.topic))
        } else {
            (Vec::new(), outcome.timers)
        };
        let recovering = role == Role::Session;
        let intents = if recovering {
            record_resume_timers(&sql, &resume_timers, now)
                .map_err(|error| worker::Error::RustError(error.to_string()))?
        } else {
            Vec::new()
        };
        if !timers.is_empty() || !intents.is_empty() || recovering {
            let kernel = self
                .load_kernel(true)
                .await
                .map_err(|e| worker::Error::RustError(e.to_string()))?;
            self.spawn_resume_tasks(kernel.clone(), sql.clone(), intents)
                .await;
            if !timers.is_empty() || recovering {
                self.state
                    .wait_until(run_alarm_timers(kernel, timers, recovering));
            }
        }
        if role == Role::Pool && outcome.idle_maintenance {
            self.spawn_pool_maintenance(sql, now).await?;
        }
        Response::empty()
    }
    async fn fetch(&self, mut req: Request) -> worker::Result<Response> {
        if self.role == Role::Account {
            return account::dispatch(self.state.as_ref(), &self.env, &mut req, &self.account_ready).await;
        }
        match self.dispatch(&mut req).await {
            Ok(response) => Ok(response),
            Err(error) => error_response(&error, (self.role == Role::Pool).then_some(&self.env)),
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
            plugin.id == approval_resume::OWNER
                && plugin.state == nacho_kernel::PluginState::Active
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
async fn run_alarm_timers(
    kernel: Kernel,
    timers: Vec<nacho_contracts::timer::ScheduleTimerReq>,
    recovering: bool,
) {
    let _ = crate::deadline::within(alarm::ALARM_BUDGET_MS, async {
        if timers.iter().any(|t| t.owner_plugin_id == "nacho.automations") {
            hydrate_session_providers(&kernel).await;
        }
        for timer in timers {
            let active = kernel.status().plugins.into_iter().any(|plugin| {
                plugin.id == timer.owner_plugin_id
                    && plugin.state == nacho_kernel::PluginState::Active
            });
            if active && let Ok(data) = Payload::json(&timer.payload) {
                let _ = kernel.emit(&timer.topic, data).await;
            }
        }
        if recovering {
            recover_orchestration(&kernel).await;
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
        kernel.call_service(services::STORAGE, "providers_overlay_refresh", overlay_payload),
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

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::pin::pin;
    use std::sync::{Arc, Mutex};
    use std::task::{Context as TaskContext, Poll, Waker};

    use nacho_contracts::session::{
        GetEventsRes, SessionEvent, SessionKind, SessionMeta, TitleSource,
    };
    use nacho_kernel::{BoxFuture, Context, Manifest, PluginInstance};

    use super::*;

    fn block_on<F: Future>(fut: F) -> F::Output {
        let mut fut = pin!(fut);
        let mut cx = TaskContext::from_waker(Waker::noop());
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(out) => out,
            Poll::Pending => panic!("unexpected pending future in worker_app test"),
        }
    }

    fn meta(id: &str, kind: SessionKind, parent: Option<&str>) -> SessionMeta {
        SessionMeta {
            id: id.into(),
            title: id.into(),
            title_source: TitleSource::Seed,
            parent_session_id: parent.map(str::to_owned),
            forked_from_seq: None,
            kind,
            archived: false,
            created_at_ms: 1,
            updated_at_ms: 1,
        }
    }

    struct MockSessionPlugin {
        sessions: BTreeMap<String, SessionMeta>,
        calls: Arc<Mutex<Vec<String>>>,
    }

    impl PluginInstance for MockSessionPlugin {
        fn describe(&self) -> Manifest {
            Manifest {
                id: "test.session".into(),
                version: "0.1.0".into(),
                provides: vec![services::SESSION.into()],
                requires: Vec::new(),
            }
        }

        fn mount<'a>(
            &'a self,
            ctx: Context,
            _: Payload,
        ) -> BoxFuture<'a, Result<(), KernelError>> {
            Box::pin(async move {
                ctx.provide_service(services::SESSION)?;
                Ok(())
            })
        }

        fn invoke_service<'a>(
            &'a self,
            _: &'a str,
            method: &'a str,
            input: Payload,
        ) -> BoxFuture<'a, Result<Payload, KernelError>> {
            Box::pin(async move {
                self.calls.lock().unwrap().push(method.to_owned());
                match method {
                    "get_session" => {
                        let req: GetSessionReq = input.parse_json()?;
                        Payload::json(&GetSessionRes {
                            session: self.sessions.get(&req.id).cloned(),
                        })
                    }
                    "list_sessions" => Payload::json(&ListSessionsRes {
                        sessions: self.sessions.values().cloned().collect(),
                    }),
                    "get_events" => {
                        let req: GetEventsReq = input.parse_json()?;
                        Payload::json(&GetEventsRes {
                            events: vec![SessionEvent {
                                seq: req.after_seq + 1,
                                session_id: req.session_id,
                                kind: "message".into(),
                                payload: json!({ "content": "hi" }),
                            }],
                        })
                    }
                    other => Err(KernelError::plugin("unknown", other)),
                }
            })
        }
    }

    struct CountingWorkspacePlugin {
        snapshots: Arc<Mutex<usize>>,
        files: BTreeMap<String, String>,
    }

    impl PluginInstance for CountingWorkspacePlugin {
        fn describe(&self) -> Manifest {
            Manifest {
                id: "test.workspace".into(),
                version: "0.1.0".into(),
                provides: vec![services::WORKSPACE.into()],
                requires: Vec::new(),
            }
        }

        fn mount<'a>(
            &'a self,
            ctx: Context,
            _: Payload,
        ) -> BoxFuture<'a, Result<(), KernelError>> {
            Box::pin(async move {
                ctx.provide_service(services::WORKSPACE)?;
                Ok(())
            })
        }

        fn invoke_service<'a>(
            &'a self,
            _: &'a str,
            method: &'a str,
            _: Payload,
        ) -> BoxFuture<'a, Result<Payload, KernelError>> {
            Box::pin(async move {
                if method == "snapshot" {
                    *self.snapshots.lock().unwrap() += 1;
                    return Payload::json(&SnapshotRes {
                        files: self.files.clone(),
                    });
                }
                Err(KernelError::plugin("unknown", method))
            })
        }
    }

    fn session_kernel() -> (Kernel, Arc<Mutex<Vec<String>>>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut sessions = BTreeMap::new();
        sessions.insert("root".into(), meta("root", SessionKind::Thread, None));
        sessions.insert(
            "sub-1".into(),
            meta("sub-1", SessionKind::Subagent, Some("root")),
        );
        let kernel = Kernel::new();
        block_on(kernel.register_plugin(
            Arc::new(MockSessionPlugin {
                sessions,
                calls: calls.clone(),
            }),
            Payload::empty(),
        ))
        .unwrap();
        (kernel, calls)
    }

    fn workspace_kernel() -> (Kernel, Arc<Mutex<usize>>) {
        let snapshots = Arc::new(Mutex::new(0_usize));
        let mut files = BTreeMap::new();
        files.insert("src/lib.rs".into(), "pub fn a() {}".into());
        let kernel = Kernel::new();
        block_on(kernel.register_plugin(
            Arc::new(CountingWorkspacePlugin {
                snapshots: snapshots.clone(),
                files,
            }),
            Payload::empty(),
        ))
        .unwrap();
        (kernel, snapshots)
    }

    fn clean_sandbox_payload() -> Value {
        json!({
            "source": "boat_vm",
            "files": {},
            "deleted_files": [],
            "diffs": {},
            "status": {
                "is_repo": true,
                "branch": "main",
                "files": [],
                "total_additions": 0,
                "total_deletions": 0
            }
        })
    }

    #[test]
    fn direct_root_get_events_skips_list_sessions_and_fetches_children_only_when_needed() {
        let (kernel, calls) = session_kernel();
        let (status, page) = block_on(load_events_page(
            &kernel,
            EventPoll {
                session_id: "root".into(),
                child: None,
                after_seq: 0,
                limit: Some(256),
                may_have_children: false,
            },
        ))
        .unwrap();
        assert_eq!(status, 200);
        assert_eq!(page["events"].as_array().unwrap().len(), 1);
        assert_eq!(*calls.lock().unwrap(), vec!["get_events"]);

        calls.lock().unwrap().clear();
        let (status, _) = block_on(load_events_page(
            &kernel,
            EventPoll {
                session_id: "root".into(),
                child: None,
                after_seq: 0,
                limit: Some(1),
                may_have_children: true,
            },
        ))
        .unwrap();
        assert_eq!(status, 200);
        assert_eq!(*calls.lock().unwrap(), vec!["get_events"]);

        calls.lock().unwrap().clear();
        let (status, page) = block_on(load_events_page(
            &kernel,
            EventPoll {
                session_id: "root".into(),
                child: None,
                after_seq: 0,
                limit: Some(256),
                may_have_children: true,
            },
        ))
        .unwrap();
        assert_eq!(status, 200);
        assert_eq!(page["children"][0]["id"], "sub-1");
        assert_eq!(*calls.lock().unwrap(), vec!["get_events", "list_sessions"]);
    }

    #[test]
    fn child_get_events_uses_get_session_and_preserves_unknown_child_404() {
        let (kernel, calls) = session_kernel();
        let (status, page) = block_on(load_events_page(
            &kernel,
            EventPoll {
                session_id: "root".into(),
                child: Some("sub-1".into()),
                after_seq: 0,
                limit: Some(10),
                may_have_children: false,
            },
        ))
        .unwrap();
        assert_eq!(status, 200);
        assert_eq!(page["events"][0]["session_id"], "sub-1");
        assert_eq!(*calls.lock().unwrap(), vec!["get_session", "get_events"]);

        for invalid in ["missing", "root"] {
            calls.lock().unwrap().clear();
            let (status, err) = block_on(load_events_page(
                &kernel,
                EventPoll {
                    session_id: "root".into(),
                    child: Some(invalid.into()),
                    after_seq: 0,
                    limit: None,
                    may_have_children: false,
                },
            ))
            .unwrap();
            assert_eq!(status, 404);
            assert_eq!(err["error"], "unknown_child");
            assert_eq!(*calls.lock().unwrap(), vec!["get_session"]);
        }
    }

    #[test]
    fn remote_changes_skips_workspace_snapshot_when_clean_and_revision_unchanged() {
        let (kernel, snapshots) = workspace_kernel();
        let clean_ctx = ChangesContext {
            session_id: "s1",
            receipt_revision: Some("rev-1"),
            clean_revision: Some("rev-1"),
            vfs_empty: false,
        };
        let (res, became_clean) = block_on(resolve_remote_changes_with(
            &kernel,
            clean_sandbox_payload(),
            &clean_ctx,
            |_, _| panic!("diff should be skipped on clean workspace"),
        ))
        .unwrap();
        assert_eq!(*snapshots.lock().unwrap(), 0);
        assert!(!became_clean);
        assert_eq!(res["source"], "boat_vm");
        assert_eq!(res["status"]["branch"], "main");
        assert_eq!(res["revision"], "rev-1");
        assert_eq!(res["conflicts"], json!([]));

        let (null_res, _) = block_on(resolve_remote_changes_with(
            &kernel,
            Value::Null,
            &clean_ctx,
            |_, _| panic!("diff should be skipped on clean isolate"),
        ))
        .unwrap();
        assert_eq!(*snapshots.lock().unwrap(), 0);
        assert_eq!(null_res["source"], "isolate_vfs");
        assert_eq!(null_res["revision"], "rev-1");
    }

    #[test]
    fn remote_changes_runs_snapshot_when_sandbox_or_vfs_is_dirty() {
        let (kernel, snapshots) = workspace_kernel();
        let clean_ctx = ChangesContext {
            session_id: "s1",
            receipt_revision: Some("rev-1"),
            clean_revision: Some("rev-1"),
            vfs_empty: false,
        };
        let dirty_sandbox = json!({
            "source": "boat_vm",
            "files": { "src/lib.rs": "changed" },
            "deleted_files": []
        });
        let (_, became_clean) = block_on(resolve_remote_changes_with(
            &kernel,
            dirty_sandbox,
            &clean_ctx,
            |snap, mut payload| {
                assert_eq!(snap.len(), 1);
                payload["conflicts"] = json!([]);
                Ok(payload)
            },
        ))
        .unwrap();
        assert_eq!(*snapshots.lock().unwrap(), 1);
        assert!(!became_clean);

        let mutated_ctx = ChangesContext {
            session_id: "s1",
            receipt_revision: Some("rev-1"),
            clean_revision: None,
            vfs_empty: false,
        };
        let (_, became_clean) = block_on(resolve_remote_changes_with(
            &kernel,
            clean_sandbox_payload(),
            &mutated_ctx,
            |_, mut payload| {
                payload["conflicts"] = json!([]);
                Ok(payload)
            },
        ))
        .unwrap();
        assert_eq!(*snapshots.lock().unwrap(), 2);
        assert!(became_clean);
    }

    #[test]
    fn changes_view_projects_status_and_filtered_diff_without_files_payload() {
        let full = json!({
            "source": "boat_vm",
            "files": { "a.rs": "huge", "b.rs": "huge2" },
            "deleted_files": [],
            "status": {
                "is_repo": true,
                "branch": "main",
                "files": [],
                "total_additions": 3,
                "total_deletions": 1
            },
            "diffs": {
                "a.rs": { "path": "a.rs", "diff": "+a" },
                "b.rs": { "path": "b.rs", "diff": "+b" }
            }
        });
        assert!(project_changes_view(&full, None, None).is_none());

        let status = project_changes_view(&full, Some("status"), None).unwrap();
        assert_eq!(status["source"], "boat_vm");
        assert_eq!(status["status"]["total_additions"], 3);
        assert!(status.get("files").is_none());
        assert!(status.get("diffs").is_none());

        let diff = project_changes_view(&full, Some("diff"), Some("a.rs")).unwrap();
        assert_eq!(diff["diffs"]["a.rs"]["diff"], "+a");
        assert!(diff["diffs"].get("b.rs").is_none());
        assert!(diff.get("files").is_none());

        let isolate_status = project_changes_view(&Value::Null, Some("status"), None).unwrap();
        assert_eq!(isolate_status["source"], "isolate_vfs");
        assert_eq!(isolate_status["status"]["is_repo"], false);
    }
}