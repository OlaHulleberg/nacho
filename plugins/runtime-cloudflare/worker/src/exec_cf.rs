use std::collections::BTreeMap;
use std::sync::Mutex;

use js_sys::{Array, Object, Promise, Reflect};
use nacho_contracts::exec::{
    ComputeTier, ExecBackendHint, ExecRequest, ExecResult, ExecWorkspaceReq, ExecWorkspaceRes,
};
use nacho_contracts::sandbox::SandboxExecReq;
use nacho_contracts::services;
use nacho_contracts::storage::{KvGetReq, KvGetRes};
use nacho_contracts::tools::PendingToolCall;
use nacho_contracts::workspace::SnapshotReq;
use nacho_contracts::workspace_git::WorkspaceGitAccessRes;
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use serde_json::json;
use wasm_bindgen::JsValue;
use wasm_bindgen::closure::Closure;
use worker::Env;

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

use isolate_cf::{ShellIsolateOutcome, ShellRunFlags};

const PLUGIN_ID: &str = "nacho.cf.exec";
const VERSION: &str = "0.2.0";
pub(crate) const LOADER_BINDING: &str = "LOADER";
const ISOLATE_BACKEND: &str = "cf-isolate";
pub(crate) const COMPATIBILITY_DATE: &str = "2026-11-01";
const MAIN_MODULE: &str = "nacho-exec.js";
const USER_MODULE: &str = "user-code.js";
const EXEC_URL: &str = "https://nacho.internal/exec";

pub(crate) use crate::workspace_broker::SessionGates;

pub struct CfExecRouterPlugin {
    peers: std::sync::Arc<crate::peer_threads::CfPeerThreads>,
    tickets: crate::output_ticket::Tickets,
    env: Env,
    hub: StreamHub,
    pub(crate) broker: crate::workspace_broker::Store,
    gates: SessionGates,
    sql: worker::SqlStorage,
    ctx: Mutex<Option<Context>>,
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
        state: &worker::State,
        peers: std::sync::Arc<crate::peer_threads::CfPeerThreads>,
    ) -> Self {
        Self {
            peers,
            tickets,
            env,
            hub,
            sql: state.storage().sql(),
            broker: crate::workspace_broker::Store::new(state.storage())
                .with_owner(state.id().to_string()),
            gates: SessionGates::default(),
            ctx: Mutex::new(None),
        }
    }

    pub(crate) fn with_gates(mut self, gates: SessionGates) -> Self {
        self.gates = gates;
        self
    }

    pub(crate) fn gates(&self) -> &SessionGates {
        &self.gates
    }

    pub(crate) async fn lock_session(
        &self,
        session_id: &str,
    ) -> futures_util::lock::OwnedMutexGuard<()> {
        self.gates.lock(session_id).await
    }

    pub(crate) fn mounted_ctx(&self) -> Option<Context> {
        self.ctx
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    async fn run_isolate(&self, req: ExecRequest) -> Result<ExecResult, KernelError> {
        let program = nacho_codemode::javascript::Program::new(&req, serde_json::Value::Null);
        javascript::run(self, program, false).await?.parse_json()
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
        is_available(&self.env, &self.sql, session_id).await
    }

    async fn run_container(
        &self,
        req: ExecRequest,
        event_session_id: &str,
    ) -> Result<ExecResult, KernelError> {
        let mounted = self.mounted_ctx();
        if let Some(ctx) = mounted.as_ref() {
            match self.try_pool(ctx, &req).await {
                Ok(Some(result)) => return Ok(result),
                Ok(None) => {}
                Err(message) => return Ok(error_exec_result(message, "sandbox-pool")),
            }
        }
        self.run_container_direct(req, mounted.as_ref(), event_session_id)
            .await
    }

    async fn run_container_direct(
        &self,
        mut req: ExecRequest,
        mounted: Option<&Context>,
        event_session_id: &str,
    ) -> Result<ExecResult, KernelError> {
        if !is_available(&self.env, &self.sql, &req.session_id).await {
            return Ok(error_exec_result(
                "No Linux sandbox/container provider is ready. Configure Boat.dev in Settings -> Sandboxes or deploy Cloudflare Containers, or use Tier 1 POSIX/JS isolate tools.".to_owned(),
                CONTAINER_BACKEND,
            ));
        }
        let minted = if req.git_handle.is_none() {
            self.mint_git_handle(&req, event_session_id, &req.session_id)
                .await
        } else {
            None
        };
        if let Some(ref handle) = minted {
            req.git_handle = Some(handle.clone());
        }
        let git = mounted.map(|ctx| GitExecContext {
            ctx,
            session_id: &req.session_id,
            logical_session_id: req.logical_session_id.as_deref(),
            invocation: req.invocation.as_ref(),
            handle: req.git_handle.as_deref(),
        });
        let exec_ctx = ExecContext {
            broker: &self.broker,
            gates: self.gates(),
            cwd: "",
            env_vars: &BTreeMap::new(),
            git,
        };
        let outcome =
            container_cf::exec_streaming(&self.env, &self.hub, &req, &exec_ctx, event_session_id)
                .await;
        let pending = match minted.as_deref() {
            Some(handle) => self.finish_git_handle(handle).await,
            None => None,
        };
        match outcome {
            Ok(mut res) => {
                if pending.is_some() {
                    res.pending = pending;
                }
                Ok(res)
            }
            Err(err) => Ok(error_exec_result(err.message, CONTAINER_BACKEND)),
        }
    }

    async fn try_pool(
        &self,
        ctx: &Context,
        req: &ExecRequest,
    ) -> Result<Option<ExecResult>, String> {
        let sandbox_req = SandboxExecReq {
            exec: req.clone(),
            cwd: String::new(),
            env_vars: BTreeMap::new(),
            now_ms: Some(js_sys::Date::now() as u64),
            git_handle: req.git_handle.clone(),
        };
        match sandbox_cf::exec_via_pool(ctx, &self.env, &sandbox_req, self).await {
            Ok(res) => Ok(Some(res.result)),
            Err(KernelError::ServiceNotFound(service)) if service == services::SANDBOXES => {
                Ok(None)
            }
            Err(KernelError::Plugin { code, .. }) if code == "no_sandboxes" => Ok(None),
            Err(e) => Err(e.to_string()),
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

    pub(crate) async fn mint_git_handle(
        &self,
        req: &ExecRequest,
        logical_session_id: &str,
        workspace_session_id: &str,
    ) -> Option<String> {
        let ctx = self.mounted_ctx()?;
        let meta=turns::session_meta(&self.sql,logical_session_id)?;
        let query=Payload::json(&json!({"zone_id":meta.zone_id})).ok()?;
        let response=ctx.call_service(services::PERMISSIONS,"effective_grants",query).await.ok()?;
        let policy=response.parse_json::<serde_json::Value>().ok()?;
        if !matches!(policy["grants"]["github.access"]["value"].as_str(),Some("read_only"|"ask"|"full_access")){return None}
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

    pub(crate) async fn finish_git_handle(&self, handle: &str) -> Option<PendingToolCall> {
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
        let guard = self.lock_session(&req.session_id).await;
        let state = crate::workspace_broker::status(&self.broker, &req.session_id)
            .map_err(|e| plugin_err("workspace", e))?;
        if state.owner_kind != "isolate"
            || wants_elevated_tier(req.compute_tier)
            || req.backend == ExecBackendHint::Container
        {
            drop(guard);
            return self.run_container(req, event_session_id).await;
        }
        let auto = req.backend == ExecBackendHint::Auto;
        let flags = ShellRunFlags {
            abort_on_missing: auto,
            check_container: auto,
        };
        let outcome = self.run_shell_isolate(&req, flags).await?;
        let outcome = match outcome {
            ShellIsolateOutcome::NeedsContainer(missing) => {
                drop(guard);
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
            drop(guard);
            return self.run_container(req, event_session_id).await;
        }
        self.commit_shell(&req, outcome.result).await
    }

    async fn commit_shell(
        &self,
        req: &ExecRequest,
        mut result: ExecResult,
    ) -> Result<ExecResult, KernelError> {
        if !result.file_changes.is_empty() || !result.deleted_files.is_empty() {
            let mut q = ExecWorkspaceReq {
                op: "commit".into(),
                files: result.file_changes.clone(),
                deleted_files: result.deleted_files.clone(),
                ..Default::default()
            };
            crate::workspace_broker::normalize(&mut q)?;
            let ctx = self
                .mounted_ctx()
                .ok_or_else(|| plugin_err("workspace", "Not mounted"))?;
            crate::workspace_broker::View::open(&self.broker, &self.env, &ctx, &req.session_id)
                .await?
                .dispatch(&q)
                .await?;
            result.workspace_committed = true;
        }
        Ok(result)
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
    use crate::workspace_broker::{View, canonical, owner_bytes, status};
    use base64::{Engine, engine::general_purpose::STANDARD};
    req.path = canonical(&req.path)?;
    let _guard = plugin.lock_session(&req.session_id).await;
    let state = status(&plugin.broker, &req.session_id).map_err(|e| plugin_err("workspace", e))?;
    let ctx = plugin
        .mounted_ctx()
        .ok_or_else(|| plugin_err("workspace", "Not mounted"))?;
    if state.owner_kind != "isolate" {
        return owner_bytes(&plugin.broker,&plugin.env, &ctx, &req, state).await;
    }
    let bytes = View::open(&plugin.broker, &plugin.env, &ctx, &req.session_id)
        .await?
        .bytes(&req.path)
        .await?
        .ok_or_else(|| plugin_err("file_not_found", &req.path))?;
    Payload::json(&json!({"size_bytes":bytes.len(),"bytes_base64":STANDARD.encode(bytes)}))
}

fn sandbox_service(plugin: &CfExecRouterPlugin, id: &str) -> Result<&'static str, KernelError> {
    match crate::workspace_broker::status(&plugin.broker, id)
        .map_err(|e| plugin_err("workspace", e))?
        .owner_kind
        .as_str()
    {
        "boat" => Ok("service.sandbox.boat"),
        "container" => Ok("service.sandbox.cloudflare"),
        _ => Err(plugin_err("workspace", "No sandbox owner")),
    }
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
    if req.hydration.is_none() {
        req.hydration = storage_do::read_kv(&plugin.sql, "repo_hydration", &workspace_id)
            .ok()
            .flatten();
    }
    run_exec_backend(plugin, req, &logical_id).await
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
