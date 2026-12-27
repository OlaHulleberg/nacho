use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use js_sys::{Array, Object, Promise, Reflect};
use nacho_contracts::exec::{
    ComputeTier, ExecBackendHint, ExecRequest, ExecResult, ExecWorkspaceReq, ExecWorkspaceRes,
};
use nacho_contracts::sandbox::SandboxExecReq;
use nacho_contracts::services;
use nacho_contracts::storage::{KvGetReq, KvGetRes};
use nacho_contracts::tools::PendingToolCall;
use nacho_contracts::workspace::{SnapshotReq, SnapshotRes};
use nacho_contracts::workspace_git::WorkspaceGitAccessRes;
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use wasm_bindgen::JsValue;
use wasm_bindgen::closure::Closure;
use worker::{Env, Headers, Method, Request, RequestInit};

use crate::container_cf::{
    self, CONTAINER_BACKEND, ExecContext, GitExecContext, await_js, call_js, is_available,
    js_message, lookup_binding,
};
use crate::sandbox_cf;
use crate::stream_cf::StreamHub;
use crate::workspace_ops;
use crate::{peer_threads, storage_do, worker_app::turns};

mod isolate_cf;
mod javascript;
mod outputs;
mod transfer;

use isolate_cf::{ShellIsolateOutcome, ShellOutcome, ShellRunFlags};

const PLUGIN_ID: &str = "nacho.cf.exec";
const VERSION: &str = "0.2.0";
const LOADER_BINDING: &str = "LOADER";
const ISOLATE_BACKEND: &str = "cf-isolate";
const COMPATIBILITY_DATE: &str = "2026-11-01";
const MAIN_MODULE: &str = "nacho-exec.js";
const USER_MODULE: &str = "user-code.js";
const EXEC_URL: &str = "https://nacho.internal/exec";

const ISOLATE_MAIN_JS: &str = r#"import runUser from "./user-code.js";
export default {
  async fetch(request) {
    const body = await request.json();
    const files = Object.assign({}, body.files || {});
    const stdout = [];
    const stderr = [];
    const fileChanges = {};
    const deletedFiles = [];
    const capture = (sink) => (...items) => sink.push(items.map((item) => String(item)).join(" "));
    const outConsole = { log: capture(stdout), info: capture(stdout), error: capture(stderr), warn: capture(stderr) };
    const fs = {
      read: (path) => files[path] ?? "",
      exists: (path) => Object.prototype.hasOwnProperty.call(files, path),
      write: (path, content) => {
        const text = String(content);
        files[path] = text;
        fileChanges[path] = text;
      },
      remove: (path) => {
        delete files[path];
        delete fileChanges[path];
        deletedFiles.push(path);
      },
      list: (prefix = "") => Object.keys(files).filter((k) => !prefix || k.startsWith(prefix)).sort(),
    };
    let exitCode = 0;
    try {
      const value = await runUser(fs, files, outConsole);
      if (value !== undefined) stdout.push(String(value));
    } catch (error) {
      exitCode = 1;
      stderr.push(String(error && error.stack ? error.stack : error));
    }
    return Response.json({
      stdout: stdout.join("\n"),
      stderr: stderr.join("\n"),
      exit_code: exitCode,
      file_changes: fileChanges,
      deleted_files: deletedFiles,
      backend_used: "cf-isolate",
    });
  },
};
"#;

async fn workspace_call<Req: Serialize, Res: DeserializeOwned>(
    ctx: &Context,
    method: &str,
    request: &Req,
) -> Result<Res, KernelError> {
    let payload = Payload::json(request)?;
    let output = ctx
        .call_service(services::WORKSPACE, method, payload)
        .await?;
    output.parse_json()
}

#[derive(Default)]
struct ContainerState {
    cwd: String,
    env_vars: BTreeMap<String, String>,
    pending_deletes: Vec<String>,
    synced_hashes: BTreeMap<String, u64>,
}

#[derive(Default)]
struct SessionShellCtx {
    cwd: String,
    env: BTreeMap<String, String>,
    pending_deletes: BTreeSet<String>,
    synced_hashes: BTreeMap<String, u64>,
}

pub struct CfExecRouterPlugin {
    peers: std::sync::Arc<crate::peer_threads::CfPeerThreads>,
    tickets: crate::output_ticket::Tickets,
    env: Env,
    hub: StreamHub,
    pub(crate) broker: crate::workspace_broker::Store,
    owner_gate: futures_util::lock::Mutex<()>,
    sql: worker::SqlStorage,
    ctx: Mutex<Option<Context>>,
    sessions: Mutex<BTreeMap<String, SessionShellCtx>>,
    fingerprints: Mutex<workspace_ops::FingerprintCache>,
}

#[derive(Serialize)]
struct IsolateBody<'a> {
    files: &'a BTreeMap<String, String>,
}

fn json_failure(error: serde_json::Error) -> KernelError {
    KernelError::Serialization(error.to_string())
}

fn plugin_err(code: &str, message: impl Into<String>) -> KernelError {
    KernelError::plugin(code, message.into())
}

fn set(target: &Object, name: &str, value: &JsValue) -> Result<(), KernelError> {
    Reflect::set(target, &JsValue::from_str(name), value)
        .map_err(|e| plugin_err("exec_javascript", js_message(&e)))?;
    Ok(())
}

fn loader_options(main: &str, user: &str) -> Result<JsValue, KernelError> {
    let modules = Object::new();
    set(&modules, MAIN_MODULE, &JsValue::from_str(main))?;
    set(&modules, USER_MODULE, &JsValue::from_str(user))?;
    let options = Object::new();
    set(
        &options,
        "compatibilityDate",
        &JsValue::from_str(COMPATIBILITY_DATE),
    )?;
    set(&options, "mainModule", &JsValue::from_str(MAIN_MODULE))?;
    set(&options, "modules", &modules)?;
    set(&options, "globalOutbound", &JsValue::NULL)?;
    Ok(options.into())
}

fn entrypoint_options(timeout_ms: u64) -> Result<JsValue, KernelError> {
    let limits = Object::new();
    set(
        &limits,
        "cpuMs",
        &JsValue::from(timeout_ms.clamp(1, 300_000) as u32),
    )?;
    let options = Object::new();
    set(&options, "limits", &limits)?;
    Ok(options.into())
}

fn js_worker_id(user: &str) -> String {
    workspace_ops::dynamic_worker_id(
        "nacho-js",
        &[
            COMPATIBILITY_DATE.as_bytes(),
            ISOLATE_MAIN_JS.as_bytes(),
            user.as_bytes(),
        ],
    )
}

fn js_loader_callback(user: String) -> Closure<dyn FnMut() -> JsValue> {
    Closure::wrap(Box::new(move || -> JsValue {
        match loader_options(ISOLATE_MAIN_JS, &user) {
            Ok(options) => Promise::resolve(&options).into(),
            Err(err) => Promise::reject(&JsValue::from_str(&err.to_string())).into(),
        }
    }) as Box<dyn FnMut() -> JsValue>)
}

fn isolate_post_request(files: &BTreeMap<String, String>) -> Result<Request, KernelError> {
    let body = serde_json::to_string(&IsolateBody { files }).map_err(json_failure)?;
    let headers = Headers::new();
    headers
        .set("content-type", "application/json")
        .map_err(|e| plugin_err("exec_worker", e.to_string()))?;
    let mut init = RequestInit::new();
    init.with_method(Method::Post);
    init.with_headers(headers);
    init.with_body(Some(JsValue::from_str(&body)));
    Request::new_with_init(EXEC_URL, &init).map_err(|e| plugin_err("exec_worker", e.to_string()))
}

fn parse_result(text: &str, backend: &str) -> Result<ExecResult, KernelError> {
    let mut value: serde_json::Value = serde_json::from_str(text).map_err(json_failure)?;
    if let Some(object) = value.as_object_mut() {
        object.insert(
            "backend_used".to_owned(),
            serde_json::Value::String(backend.to_owned()),
        );
    }
    serde_json::from_value(value).map_err(json_failure)
}

fn wants_elevated_tier(tier: Option<ComputeTier>) -> bool {
    matches!(tier, Some(ComputeTier::Standard | ComputeTier::Large))
}

fn is_shell(language: &str) -> bool {
    matches!(
        language.trim().to_ascii_lowercase().as_str(),
        "shell" | "sh" | "bash" | "zsh"
    )
}

fn is_javascript(language: &str) -> bool {
    matches!(
        language.trim().to_ascii_lowercase().as_str(),
        "" | "js" | "javascript" | "ts" | "typescript" | "nacho-script"
    )
}

fn error_exec_result(stderr: String, backend: &str) -> ExecResult {
    ExecResult {
        workspace_epoch: None,
        workspace_head_seq: None,
        workspace_committed: false,
        stdout: String::new(),
        stderr,
        exit_code: 1,
        file_changes: BTreeMap::new(),
        deleted_files: Vec::new(),
        backend_used: backend.to_owned(),
        pending: None,
    }
}

impl CfExecRouterPlugin {
    pub(crate) fn new(
        env: Env,
        hub: StreamHub,
        tickets: crate::output_ticket::Tickets,
        storage: worker::Storage,
        peers: std::sync::Arc<crate::peer_threads::CfPeerThreads>,
    ) -> Self {
        Self {
            peers,
            tickets,
            env,
            hub,
            sql: storage.sql(),
            broker: worker::send::SendWrapper::new(storage),
            owner_gate: futures_util::lock::Mutex::new(()),
            ctx: Mutex::new(None),
            sessions: Mutex::new(BTreeMap::new()),
            fingerprints: Mutex::new(workspace_ops::FingerprintCache::default()),
        }
    }

    pub(crate) async fn lock_owner(&self) -> futures_util::lock::MutexGuard<'_, ()> {
        self.owner_gate.lock().await
    }

    pub(crate) fn mounted_ctx(&self) -> Option<Context> {
        self.ctx
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn session_ctx(
        &self,
        session_id: &str,
    ) -> (
        String,
        BTreeMap<String, String>,
        Vec<String>,
        BTreeMap<String, u64>,
    ) {
        let guard = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .get(session_id)
            .map(|ctx| {
                (
                    ctx.cwd.clone(),
                    ctx.env.clone(),
                    ctx.pending_deletes.iter().cloned().collect(),
                    ctx.synced_hashes.clone(),
                )
            })
            .unwrap_or_default()
    }

    fn save_session_ctx(&self, session_id: &str, outcome: &ShellOutcome) {
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = guard.entry(session_id.to_owned()).or_default();
        entry.cwd = outcome.cwd.clone();
        entry.env = outcome.env.clone();
        for path in outcome.result.file_changes.keys() {
            entry.pending_deletes.remove(path);
        }
        for path in &outcome.result.deleted_files {
            entry.pending_deletes.insert(path.clone());
        }
    }

    fn record_container_sync(
        &self,
        session_id: &str,
        workspace_files: &BTreeMap<String, String>,
        res: &ExecResult,
        deferred: bool,
    ) {
        if res.workspace_epoch.is_some() {
            return;
        }
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = guard.entry(session_id.to_owned()).or_default();
        entry.pending_deletes.clear();
        if !deferred {
            entry.synced_hashes = workspace_files
                .iter()
                .map(|(k, v)| (k.clone(), container_cf::content_hash(v)))
                .collect();
        }
        for (path, content) in &res.file_changes {
            entry
                .synced_hashes
                .insert(path.clone(), container_cf::content_hash(content));
        }
        for path in &res.deleted_files {
            entry.synced_hashes.remove(path);
        }
    }

    async fn workspace_files(
        &self,
        session_id: &str,
    ) -> Result<BTreeMap<String, String>, KernelError> {
        let ctx = self.mounted_ctx().ok_or_else(|| {
            plugin_err(
                "workspace_unavailable",
                "Workspace service is not available on this runtime.",
            )
        })?;
        let request = SnapshotReq {
            session_id: session_id.to_owned(),
        };
        let response: SnapshotRes = workspace_call(&ctx, "snapshot", &request).await?;
        Ok(response.files)
    }

    async fn materialize_workspace(&self, req: &mut ExecRequest) -> Result<(), KernelError> {
        if req.workspace_deferred {
            let status = crate::workspace_broker::status(&self.broker, &req.session_id)
                .map_err(|e| plugin_err("workspace_owner", e))?;
            if status.owner_kind == "isolate" {
                req.workspace_files = self.workspace_files(&req.session_id).await?;
            }
            req.workspace_deferred = false;
        }
        Ok(())
    }

    async fn run_isolate(&self, mut req: ExecRequest) -> Result<ExecResult, KernelError> {
        self.materialize_workspace(&mut req).await?;
        let user = format!(
            "export default async function(fs, files, console) {{\n{}\n}}\n",
            req.code
        );
        let worker_id = js_worker_id(&user);
        let env = JsValue::from(self.env.clone());
        let loader = lookup_binding(&env, LOADER_BINDING)
            .map_err(|e| plugin_err("binding_missing", e))?;
        let code_cb = js_loader_callback(user);
        let worker = match await_js(
            call_js(
                &loader,
                "get",
                &Array::of2(&JsValue::from_str(&worker_id), code_cb.as_ref()),
            )
            .map_err(|e| plugin_err("exec_javascript", e))?,
        )
        .await
        {
            Ok(worker) => worker,
            Err(err) => return Ok(error_exec_result(err, ISOLATE_BACKEND)),
        };
        let entry_options = entrypoint_options(crate::deadline::request_ms(Some(req.timeout_ms)))?;
        let entry = await_js(
            call_js(
                &worker,
                "getEntrypoint",
                &Array::of2(&JsValue::NULL, &entry_options),
            )
            .map_err(|e| plugin_err("exec_javascript", e))?,
        )
        .await
        .map_err(|e| plugin_err("exec_javascript", e))?;
        let request = isolate_post_request(&req.workspace_files)?;
        let request_js = JsValue::from(request.inner().to_owned());
        let response = match await_js(
            call_js(&entry, "fetch", &Array::of1(&request_js))
                .map_err(|e| plugin_err("exec_javascript", e))?,
        )
        .await
        {
            Ok(resp) => resp,
            Err(err) => return Ok(error_exec_result(err, ISOLATE_BACKEND)),
        };
        drop(code_cb);
        let text_js = await_js(
            call_js(&response, "text", &Array::new())
                .map_err(|e| plugin_err("exec_response", e))?,
        )
        .await
        .map_err(|e| plugin_err("exec_response", e))?;
        let text = text_js
            .as_string()
            .ok_or_else(|| plugin_err("exec_response", "isolate returned non-text response"))?;
        parse_result(&text, ISOLATE_BACKEND)
    }

    async fn workspace_session_id(&self, session_id: &str) -> String {
        let Some(ctx) = self.mounted_ctx() else {
            return session_id.to_owned();
        };
        let request = KvGetReq {
            namespace: "orchestration_workspace".to_owned(),
            key: session_id.to_owned(),
        };
        let Ok(payload) = Payload::json(&request) else {
            return session_id.to_owned();
        };
        let Ok(out) = ctx.call_service(services::STORAGE, "kv_get", payload).await else {
            return session_id.to_owned();
        };
        let Ok(res) = out.parse_json::<KvGetRes>() else {
            return session_id.to_owned();
        };
        res.value
            .as_ref()
            .and_then(|value| value.get("root_session_id"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|root| !root.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| session_id.to_owned())
    }

    async fn has_tier2_sandbox(&self, session_id: &str) -> bool {
        if self.mounted_ctx().is_some() && sandbox_cf::has_any_sandbox(&self.env).await {
            return true;
        }
        is_available(&self.env, session_id).await
    }

    async fn run_container(
        &self,
        req: ExecRequest,
        event_session_id: &str,
    ) -> Result<ExecResult, KernelError> {
        let (cwd, env_vars, pending_deletes, synced_hashes) = self.session_ctx(&req.session_id);
        let state = ContainerState {
            cwd,
            env_vars,
            pending_deletes,
            synced_hashes,
        };
        let mounted = self.mounted_ctx();
        if let Some(ctx) = mounted.as_ref() {
            match self.try_pool(ctx, &req, &state).await {
                Ok(Some(result)) => return Ok(result),
                Ok(None) => {}
                Err(message) => return Ok(error_exec_result(message, "sandbox-pool")),
            }
        }
        let _owner = self.lock_owner().await;
        if !is_available(&self.env, &req.session_id).await {
            return Ok(error_exec_result(
                "No Linux sandbox/container provider is ready. Configure Boat.dev in Settings -> Sandboxes or deploy Cloudflare Containers, or use Tier 1 POSIX/JS isolate tools.".to_owned(),
                CONTAINER_BACKEND,
            ));
        }
        let git = mounted.as_ref().map(|ctx| GitExecContext {
            ctx,
            session_id: &req.session_id,
            logical_session_id: req.logical_session_id.as_deref(),
            invocation: req.invocation.as_ref(),
            handle: req.git_handle.as_deref(),
        });
        let exec_ctx = ExecContext {
            broker: &self.broker,
            cwd: &state.cwd,
            env_vars: &state.env_vars,
            pending_deletes: &state.pending_deletes,
            synced_hashes: &state.synced_hashes,
            git,
        };
        match container_cf::exec_streaming(
            &self.env,
            &self.hub,
            &req,
            &exec_ctx,
            event_session_id,
        )
        .await
        {
            Ok(res) => {
                self.record_container_sync(
                    &req.session_id,
                    &req.workspace_files,
                    &res,
                    req.workspace_deferred,
                );
                Ok(res)
            }
            Err(err) => Ok(error_exec_result(err, CONTAINER_BACKEND)),
        }
    }

    async fn try_pool(
        &self,
        ctx: &Context,
        req: &ExecRequest,
        state: &ContainerState,
    ) -> Result<Option<ExecResult>, String> {
        let sandbox_req = SandboxExecReq {
            exec: req.clone(),
            cwd: state.cwd.clone(),
            env_vars: state.env_vars.clone(),
            pending_deletes: state.pending_deletes.clone(),
            synced_hashes: state.synced_hashes.clone(),
            now_ms: Some(js_sys::Date::now() as u64),
            git_handle: req.git_handle.clone(),
        };
        match sandbox_cf::exec_via_pool(ctx, &self.env, &sandbox_req, self).await {
            Ok(res) => {
                self.record_container_sync(
                    &req.session_id,
                    &req.workspace_files,
                    &res.result,
                    req.workspace_deferred,
                );
                Ok(Some(res.result))
            }
            Err(KernelError::ServiceNotFound(_)) => Ok(None),
            Err(KernelError::Plugin { code, message })
                if code != "no_sandboxes" && code != "service_not_found" =>
            {
                Err(message)
            }
            Err(_) => Ok(None),
        }
    }

    async fn bootstrap_sandbox_workspace(&self, input: Payload) -> Result<Payload, KernelError> {
        #[derive(serde::Deserialize)]
        struct BootstrapRequest {
            parent_session_id: String,
            child_session_id: String,
        }

        let req: BootstrapRequest = input.parse_json()?;
        let child = &req.child_session_id;
        if req.parent_session_id.trim().is_empty()
            || child.trim().is_empty()
            || child == &req.parent_session_id
            || !turns::session_meta(&self.sql, child).is_some_and(|m| m.is_subagent())
        {
            return Err(plugin_err(
                "invalid_request",
                "Expected a parent and a subagent session",
            ));
        }
        let source = self.workspace_session_id(&req.parent_session_id).await;
        let project = peer_threads::caller_project_id(&self.env, &self.sql, &source).await;
        let bootstrap =
            peer_threads::collect_caller_bootstrap(&self.sql, &source, project.as_deref());
        storage_do::ensure_tables(&self.sql)?;
        if let Some(hydration) = &bootstrap.repo_hydration {
            storage_do::write_rows(&self.sql, &[("repo_hydration", child, json!(hydration))])?;
        }
        if let Some(binding) = &bootstrap.git_binding {
            peer_threads::upsert_peer_binding(&self.sql, child, binding)?;
        }
        Payload::json(&json!({
            "bootstrapped": true,
            "has_hydration": bootstrap.repo_hydration.is_some(),
            "has_git_binding": bootstrap.git_binding.is_some(),
        }))
    }

    async fn mint_git_handle(
        &self,
        req: &ExecRequest,
        logical_session_id: &str,
        workspace_session_id: &str,
    ) -> Option<String> {
        let ctx = self.mounted_ctx()?;
        let invocation = req.invocation.as_ref();
        let deadline = req
            .timeout_ms
            .saturating_add(30_000)
            .clamp(1_000, 15 * 60 * 1000);
        let payload = json!({
            "session_id": workspace_session_id,
            "workspace_session_id": workspace_session_id,
            "root_session_id": turns::session_root(&self.sql, logical_session_id),
            "logical_session_id": logical_session_id,
            "kind": "user",
            "turn_id": invocation.and_then(|value| value.turn_id),
            "call_id": invocation.and_then(|value| value.call_id.clone()),
            "external": invocation.is_some_and(|value| value.external),
            "scope_read": true,
            "scope_intent": true,
            "deadline_ms": deadline,
        });
        let request = Payload::json(&payload).ok()?;
        let output = ctx
            .call_service(services::WORKSPACE_GIT, "mint_handle", request)
            .await
            .ok()?;
        let value: serde_json::Value = output.parse_json().ok()?;
        value["handle"]
            .as_str()
            .map(str::trim)
            .filter(|handle| !handle.is_empty())
            .map(str::to_owned)
    }

    async fn finish_git_handle(&self, handle: &str) -> Option<PendingToolCall> {
        let ctx = self.mounted_ctx()?;
        let request = Payload::json(&json!({ "handle": handle })).ok()?;
        let output = ctx
            .call_service(services::WORKSPACE_GIT, "finish_git", request)
            .await
            .ok()?;
        let res: WorkspaceGitAccessRes = output.parse_json().ok()?;
        res.pending
    }

    async fn run_shell_tiered(
        &self,
        req: ExecRequest,
        event_session_id: &str,
    ) -> Result<ExecResult, KernelError> {
        if req.backend == ExecBackendHint::Container
            || (req.backend == ExecBackendHint::Auto
                && crate::workspace_broker::status(&self.broker, &req.session_id)
                    .map_err(|e| plugin_err("workspace_owner", e))?
                    .owner_kind
                    != "isolate")
        {
            return self.run_container(req, event_session_id).await;
        }
        if req.backend == ExecBackendHint::Auto
            && wants_elevated_tier(req.compute_tier)
            && self.has_tier2_sandbox(&req.session_id).await
        {
            return self.run_container(req, event_session_id).await;
        }
        let (cwd, env_vars, _, _) = self.session_ctx(&req.session_id);
        let auto = req.backend == ExecBackendHint::Auto;
        let flags = ShellRunFlags {
            abort_on_missing: auto,
            check_container: auto,
        };
        let outcome = self
            .run_shell_isolate(&req, cwd, env_vars, flags)
            .await?;
        let outcome = match outcome {
            ShellIsolateOutcome::NeedsContainer(missing) => {
                if self.has_tier2_sandbox(&req.session_id).await {
                    return self.run_container(req, event_session_id).await;
                }
                return Ok(ExecResult {
                    workspace_epoch: None,
                    workspace_head_seq: None,
                    workspace_committed: false,
                    stdout: String::new(),
                    stderr: format!(
                        "cf-shell: {missing}: requires full Linux sandbox/container (none active in sandbox pool). Configure Boat.dev or Cloudflare Containers in Settings -> Sandboxes, or use Tier 1 isolate tools."
                    ),
                    exit_code: 127,
                    file_changes: BTreeMap::new(),
                    deleted_files: Vec::new(),
                    backend_used: "cf-shell".to_owned(),
                    pending: None,
                });
            }
            ShellIsolateOutcome::Done(outcome) => outcome,
        };
        if outcome.missing_command.is_some()
            && req.backend == ExecBackendHint::Auto
            && self.has_tier2_sandbox(&req.session_id).await
        {
            return self.run_container(req, event_session_id).await;
        }
        self.save_session_ctx(&req.session_id, &outcome);
        Ok(outcome.result)
    }
}

async fn dispatch(
    plugin: &CfExecRouterPlugin,
    method: &str,
    input: Payload,
) -> Result<Payload, KernelError> {
    match method {
        "exec" => {
            let result = handle_exec(plugin, input).await?;
            Payload::json(&result)
        }
        "workspace_status" => {
            let req: SnapshotReq = input.parse_json()?;
            Payload::json(
                &crate::workspace_broker::status(&plugin.broker, &req.session_id)
                    .map_err(|e| plugin_err("workspace_status", e))?,
            )
        }
        "read_container_file" => read_container_file(plugin, input.parse_json()?).await,
        "workspace" => {
            let request: ExecWorkspaceReq = input.parse_json()?;
            let result: ExecWorkspaceRes = plugin.handle_workspace(request).await?;
            Payload::json(&result)
        }
        other => Err(KernelError::plugin("unknown_method", other)),
    }
}

async fn read_container_file(
    plugin: &CfExecRouterPlugin,
    mut req: nacho_contracts::workspace::ReadFileReq,
) -> Result<Payload, KernelError> {
    req.session_id = plugin.workspace_session_id(&req.session_id).await;
    let _guard = plugin.lock_owner().await;
    workspace_ops::validate_workspace_path(&req.path)?;
    let state = crate::workspace_broker::status(&plugin.broker, &req.session_id)
        .map_err(|e| plugin_err("workspace_owner", e))?;
    if state.owner_kind != "isolate" {
        let ctx = plugin
            .mounted_ctx()
            .ok_or_else(|| plugin_err("unavailable", "No workspace"))?;
        return crate::workspace_broker::owner_bytes(&plugin.env, &ctx, &req, state).await;
    }
    if let Some(service) = sandbox_service(plugin, &req.session_id).await? {
        let ctx = plugin.mounted_ctx().ok_or_else(|| plugin_err("unavailable", "No workspace"))?;
        return ctx.call_service(&service, "read_bytes", Payload::json(&req)?).await;
    }
    let data = container_cf::read_bytes(&plugin.env, &req)
        .await
        .map_err(|err| plugin_err("unavailable", err))?;
    Payload::json(&data)
}

async fn sandbox_service(plugin: &CfExecRouterPlugin, session_id: &str) -> Result<Option<String>, KernelError> {
    let pool: nacho_contracts::sandbox::ListSandboxesRes =
        sandbox_cf::pool_call(&plugin.env, "list", &serde_json::Value::Null)
            .await
            .map_err(|err| plugin_err("pool_unavailable", err))?;
    let Some(id) = pool.session_assignments.get(session_id) else {
        return Ok(None);
    };
    let provider = pool.providers.iter().find(|view| view.provider.id == *id)
        .ok_or_else(|| plugin_err("unavailable", "Workspace provider unavailable"))?;
    Ok(Some(provider.provider.service.clone()))
}

async fn handle_exec(
    plugin: &CfExecRouterPlugin,
    input: Payload,
) -> Result<ExecResult, KernelError> {
    let mut req: ExecRequest = input.parse_json()?;
    let logical_id = req
        .logical_session_id
        .clone()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| req.session_id.clone());
    let workspace_id = plugin.workspace_session_id(&req.session_id).await;
    if workspace_id != req.session_id {
        req.session_id = workspace_id.clone();
    }
    if req.logical_session_id.is_none() {
        req.logical_session_id = Some(logical_id.clone());
    }
    let handle = plugin
        .mint_git_handle(&req, &logical_id, &workspace_id)
        .await;
    if let Some(handle) = handle.as_deref() {
        req.git_handle = Some(handle.to_owned());
    }
    let outcome = run_exec_backend(plugin, req, &logical_id).await;
    let mut result = match outcome {
        Ok(result) => result,
        Err(error) => {
            if let Some(handle) = handle.as_deref() {
                let _ = plugin.finish_git_handle(handle).await;
            }
            return Err(error);
        }
    };
    result.pending = None;
    if let Some(handle) = handle.as_deref()
        && let Some(pending) = plugin.finish_git_handle(handle).await
    {
        result.pending = Some(pending);
    }
    Ok(result)
}

async fn run_exec_backend(
    plugin: &CfExecRouterPlugin,
    req: ExecRequest,
    logical_id: &str,
) -> Result<ExecResult, KernelError> {
    if req.backend == ExecBackendHint::Container {
        plugin.run_container(req, logical_id).await
    } else if is_shell(&req.language) {
        plugin.run_shell_tiered(req, logical_id).await
    } else if is_javascript(&req.language) {
        crate::deadline::within(
            crate::deadline::exec_ms(req.timeout_ms),
            plugin.run_isolate(req),
        )
        .await
        .ok_or_else(|| plugin_err("http_timeout", "Isolate execution timed out"))?
    } else {
        let lang = req.language;
        Ok(error_exec_result(
            format!(
                "Cloudflare sandbox runs JavaScript (language: \"js\") via code_exec or POSIX shell commands via run_command. Unsupported language: {lang}"
            ),
            ISOLATE_BACKEND,
        ))
    }
}

impl PluginInstance for CfExecRouterPlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: PLUGIN_ID.to_owned(),
            version: VERSION.to_owned(),
            provides: vec![services::EXEC.to_owned()],
            requires: Vec::new(),
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service(services::EXEC)?;
            *self
                .ctx
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(ctx);
            tracing::debug!(plugin = PLUGIN_ID, "mounted");
            Ok(())
        })
    }

    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            self.ctx
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
            Ok(())
        })
    }

    fn invoke_service_with_caller<'a>(
        &'a self,
        caller: &'a nacho_kernel::Caller,
        _service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        if caller.plugin_id() == Some("nacho.codemode") && method == "javascript" {
            return Box::pin(javascript::execute(self, input));
        }
        if caller.plugin_id() == Some("nacho.orchestration") {
            match method {
                "transfer_thread_file" => return Box::pin(transfer::run(self, input)),
                "bootstrap_sandbox_workspace" => {
                    return Box::pin(self.bootstrap_sandbox_workspace(input));
                }
                _ => {}
            }
        }
        if caller.plugin_id() == Some("nacho.tools.core") {
            match method {
                "output_retention" => return Box::pin(outputs::retention(self)),
                "snapshot_output" => return Box::pin(outputs::snapshot(self, input)),
                "open_output" => return Box::pin(outputs::open(self, input)),
                "discard_output" => return Box::pin(outputs::discard(self, input)),
                _ => {}
            }
        }
        Box::pin(dispatch(self, method, input))
    }
}
