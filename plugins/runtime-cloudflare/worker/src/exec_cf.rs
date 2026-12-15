use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use js_sys::{Array, Object, Reflect};
use nacho_contracts::exec::{ComputeTier, ExecBackendHint, ExecRequest, ExecResult};
use nacho_contracts::sandbox::SandboxExecReq;
use nacho_contracts::services;
use nacho_contracts::storage::{KvGetReq, KvGetRes};
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use serde::Serialize;
use wasm_bindgen::JsValue;
use worker::{Env, Headers, Method, Request, RequestInit};

use crate::container_cf::{
    self, CONTAINER_BACKEND, ExecContext, await_js, call_js, is_available, js_message,
    lookup_binding,
};
use crate::sandbox_cf;
use crate::shell;
use crate::stream_cf::StreamHub;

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

#[derive(Default)]
struct SessionShellCtx {
    cwd: String,
    env: BTreeMap<String, String>,
    pending_deletes: BTreeSet<String>,
    synced_hashes: BTreeMap<String, u64>,
}

pub struct CfExecRouterPlugin {
    env: Env,
    hub: StreamHub,
    ctx: Mutex<Option<Context>>,
    sessions: Mutex<BTreeMap<String, SessionShellCtx>>,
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

fn loader_options(user: &str) -> Result<JsValue, KernelError> {
    let modules = Object::new();
    set(&modules, MAIN_MODULE, &JsValue::from_str(ISOLATE_MAIN_JS))?;
    set(&modules, USER_MODULE, &JsValue::from_str(user))?;
    let options = Object::new();
    set(
        &options,
        "compatibilityDate",
        &JsValue::from_str(COMPATIBILITY_DATE),
    )?;
    set(&options, "mainModule", &JsValue::from_str(MAIN_MODULE))?;
    set(&options, "modules", &modules)?;
    Ok(options.into())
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
        stdout: String::new(),
        stderr,
        exit_code: 1,
        file_changes: BTreeMap::new(),
        deleted_files: Vec::new(),
        backend_used: backend.to_owned(),
    }
}

impl CfExecRouterPlugin {
    pub fn new(env: Env, hub: StreamHub) -> Self {
        Self {
            env,
            hub,
            ctx: Mutex::new(None),
            sessions: Mutex::new(BTreeMap::new()),
        }
    }

    fn mounted_ctx(&self) -> Option<Context> {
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

    fn save_session_ctx(&self, session_id: &str, outcome: &shell::ShellRunOutcome) {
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
    ) {
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = guard.entry(session_id.to_owned()).or_default();
        entry.pending_deletes.clear();
        entry.synced_hashes = workspace_files
            .iter()
            .map(|(k, v)| (k.clone(), container_cf::content_hash(v)))
            .collect();
        for (path, content) in &res.file_changes {
            entry
                .synced_hashes
                .insert(path.clone(), container_cf::content_hash(content));
        }
        for path in &res.deleted_files {
            entry.synced_hashes.remove(path);
        }
    }

    async fn run_isolate(&self, req: ExecRequest) -> Result<ExecResult, KernelError> {
        let user = format!(
            "export default async function(fs, files, console) {{\n{}\n}}\n",
            req.code
        );
        let env = JsValue::from(self.env.clone());
        let loader = lookup_binding(&env, LOADER_BINDING)
            .map_err(|e| plugin_err("binding_missing", e))?;
        let options = loader_options(&user)?;
        let worker = match await_js(
            call_js(&loader, "load", &Array::of1(&options))
                .map_err(|e| plugin_err("exec_javascript", e))?,
        )
        .await
        {
            Ok(worker) => worker,
            Err(err) => return Ok(error_exec_result(err, ISOLATE_BACKEND)),
        };
        let entry = await_js(
            call_js(&worker, "getEntrypoint", &Array::new())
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
        req: &ExecRequest,
        event_session_id: &str,
    ) -> Result<ExecResult, KernelError> {
        let (cwd, env_vars, pending_deletes, synced_hashes) = self.session_ctx(&req.session_id);
        if let Some(ctx) = self.mounted_ctx() {
            let sandbox_req = SandboxExecReq {
                exec: req.clone(),
                cwd: cwd.clone(),
                env_vars: env_vars.clone(),
                pending_deletes: pending_deletes.clone(),
                synced_hashes: synced_hashes.clone(),
                now_ms: Some(js_sys::Date::now() as u64),
            };
            match sandbox_cf::exec_via_pool(&ctx, &self.env, &sandbox_req).await {
                Ok(res) => {
                    self.record_container_sync(&req.session_id, &req.workspace_files, &res.result);
                    return Ok(res.result);
                }
                Err(KernelError::ServiceNotFound(_)) => {}
                Err(KernelError::Plugin { code, message })
                    if code != "no_sandboxes" && code != "service_not_found" =>
                {
                    return Ok(error_exec_result(message, "sandbox-pool"));
                }
                Err(_) => {}
            }
        }
        if !is_available(&self.env, &req.session_id).await {
            return Ok(error_exec_result(
                "No Linux sandbox/container provider is ready. Configure Boat.dev in Settings -> Sandboxes or deploy Cloudflare Containers, or use Tier 1 POSIX/JS isolate tools.".to_owned(),
                CONTAINER_BACKEND,
            ));
        }
        let exec_ctx = ExecContext {
            cwd: &cwd,
            env_vars: &env_vars,
            pending_deletes: &pending_deletes,
            synced_hashes: &synced_hashes,
        };
        match container_cf::exec_streaming(
            &self.env,
            &self.hub,
            req,
            &exec_ctx,
            event_session_id,
        )
        .await
        {
            Ok(res) => {
                self.record_container_sync(&req.session_id, &req.workspace_files, &res);
                Ok(res)
            }
            Err(err) => Ok(error_exec_result(err, CONTAINER_BACKEND)),
        }
    }

    async fn run_shell_tiered(
        &self,
        req: ExecRequest,
        event_session_id: &str,
    ) -> Result<ExecResult, KernelError> {
        if req.backend == ExecBackendHint::Container {
            return self.run_container(&req, event_session_id).await;
        }
        if req.backend == ExecBackendHint::Auto
            && wants_elevated_tier(req.compute_tier)
            && self.has_tier2_sandbox(&req.session_id).await
        {
            return self.run_container(&req, event_session_id).await;
        }
        if req.backend == ExecBackendHint::Auto
            && let Some(missing) = shell::command_needs_container(&req.code)
        {
            if self.has_tier2_sandbox(&req.session_id).await {
                return self.run_container(&req, event_session_id).await;
            }
            return Ok(ExecResult {
                stdout: String::new(),
                stderr: format!(
                    "cf-shell: {missing}: requires full Linux sandbox/container (none active in sandbox pool). Configure Boat.dev or Cloudflare Containers in Settings -> Sandboxes, or use Tier 1 isolate tools."
                ),
                exit_code: 127,
                file_changes: BTreeMap::new(),
                deleted_files: Vec::new(),
                backend_used: "cf-shell".to_owned(),
            });
        }
        let (cwd, env_vars, _, _) = self.session_ctx(&req.session_id);
        let abort_on_missing = req.backend == ExecBackendHint::Auto;
        let outcome = shell::run_stateful(&req, cwd, env_vars, abort_on_missing).await;
        if outcome.missing_command.is_some()
            && req.backend == ExecBackendHint::Auto
            && self.has_tier2_sandbox(&req.session_id).await
        {
            return self.run_container(&req, event_session_id).await;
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
            let req: ExecRequest = input.parse_json()?;
            let logical_id = req.session_id.clone();
            let workspace_id = plugin.workspace_session_id(&logical_id).await;
            let req = if workspace_id != logical_id {
                ExecRequest {
                    session_id: workspace_id,
                    ..req
                }
            } else {
                req
            };
            let result = if req.backend == ExecBackendHint::Container {
                plugin.run_container(&req, &logical_id).await?
            } else if is_shell(&req.language) {
                plugin.run_shell_tiered(req, &logical_id).await?
            } else if is_javascript(&req.language) {
                crate::deadline::within(
                    crate::deadline::exec_ms(req.timeout_ms),
                    plugin.run_isolate(req),
                )
                .await
                .ok_or_else(|| plugin_err("http_timeout", "Isolate execution timed out"))??
            } else {
                let lang = req.language;
                error_exec_result(
                    format!(
                        "Cloudflare sandbox runs JavaScript (language: \"js\") via code_exec or POSIX shell commands via run_command. Unsupported language: {lang}"
                    ),
                    ISOLATE_BACKEND,
                )
            };
            Payload::json(&result)
        }
        other => Err(KernelError::plugin("unknown_method", other)),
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

    fn invoke_service<'a>(
        &'a self,
        _service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(dispatch(self, method, input))
    }
}
