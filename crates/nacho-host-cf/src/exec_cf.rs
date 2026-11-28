use std::collections::BTreeMap;

use js_sys::{Array, Function, Object, Promise, Reflect};
use nacho_contracts::exec::{ExecBackendHint, ExecRequest, ExecResult};
use nacho_contracts::services;
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use serde::Serialize;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use worker::{Env, Headers, Method, Request, RequestInit};

const PLUGIN_ID: &str = "nacho.cf.exec";
const VERSION: &str = "0.1.0";
const LOADER_BINDING: &str = "LOADER";
const CONTAINER_BINDING: &str = "SANDBOX_CONTAINER";
const ISOLATE_BACKEND: &str = "cf-isolate";
const CONTAINER_BACKEND: &str = "cf-container";
const COMPATIBILITY_DATE: &str = "2026-06-01";
const MAIN_MODULE: &str = "nacho-exec.js";
const USER_MODULE: &str = "user-code.js";
const EXEC_URL: &str = "https://nacho.internal/exec";
const CONTAINER_URL: &str = "https://sandbox.internal/exec";
const FILES_PLACEHOLDER: &str = "__NACHO_FILES__";

const ISOLATE_TEMPLATE: &str = r#"import runUser from "./user-code.js";
const NACHO_FILES = __NACHO_FILES__;
export default {
  async fetch() {
    const stdout = [];
    const stderr = [];
    const fileChanges = {};
    const deletedFiles = [];
    const capture = (sink) => (...items) => sink.push(items.map((item) => String(item)).join(" "));
    const outConsole = { log: capture(stdout), info: capture(stdout), error: capture(stderr), warn: capture(stderr) };
    const fs = {
      read: (path) => NACHO_FILES[path] ?? "",
      write: (path, content) => { fileChanges[path] = String(content); },
      remove: (path) => { deletedFiles.push(path); },
      list: () => Object.keys(NACHO_FILES),
    };
    let exitCode = 0;
    try {
      const value = await runUser(fs, NACHO_FILES, outConsole);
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

pub struct CfExecRouterPlugin {
    env: Env,
}

#[derive(Serialize)]
struct ContainerCommand<'a> {
    session_id: &'a str,
    command: &'a str,
    workspace_files: &'a BTreeMap<String, String>,
    timeout_ms: u64,
}

fn json_failure(error: serde_json::Error) -> KernelError {
    KernelError::Serialization(error.to_string())
}

fn js_message(value: &JsValue) -> String {
    if let Some(message) = value.as_string() {
        return message;
    }
    if let Ok(stack) = Reflect::get(value, &JsValue::from_str("stack"))
        && let Some(text) = stack.as_string()
        && !text.trim().is_empty()
    {
        return text;
    }
    if let Ok(msg) = Reflect::get(value, &JsValue::from_str("message"))
        && let Some(text) = msg.as_string()
        && !text.trim().is_empty()
    {
        return text;
    }
    if let Ok(text) = call(value, "toString", &Array::new())
        && let Some(rendered) = text.as_string()
        && rendered != "[object Object]"
    {
        return rendered;
    }
    js_sys::JSON::stringify(value)
        .ok()
        .and_then(|text| text.as_string())
        .filter(|text| text != "{}")
        .unwrap_or_else(|| "javascript execution error".to_owned())
}

fn js_failure(value: JsValue) -> KernelError {
    KernelError::plugin("exec_javascript", js_message(&value))
}

fn worker_failure(error: worker::Error) -> KernelError {
    KernelError::plugin("exec_worker", error.to_string())
}

fn function(target: &JsValue, name: &str) -> Result<Function, KernelError> {
    Reflect::get(target, &JsValue::from_str(name))
        .map_err(js_failure)?
        .dyn_into::<Function>()
        .map_err(|_| KernelError::plugin("exec_javascript", format!("missing function: {name}")))
}

fn call(target: &JsValue, name: &str, args: &Array) -> Result<JsValue, KernelError> {
    function(target, name)?
        .apply(target, args)
        .map_err(js_failure)
}

fn set(target: &Object, name: &str, value: &JsValue) -> Result<(), KernelError> {
    Reflect::set(target, &JsValue::from_str(name), value).map_err(js_failure)?;
    Ok(())
}

fn lookup_binding(env: &JsValue, name: &str) -> Result<JsValue, KernelError> {
    let value = Reflect::get(env, &JsValue::from_str(name)).map_err(js_failure)?;
    if value.is_undefined() || value.is_null() {
        return Err(KernelError::plugin(
            "binding_missing",
            format!("missing binding: {name}"),
        ));
    }
    Ok(value)
}

async fn await_js(value: JsValue) -> Result<JsValue, KernelError> {
    match value.dyn_into::<Promise>() {
        Ok(promise) => JsFuture::from(promise).await.map_err(js_failure),
        Err(value) => Ok(value),
    }
}

fn isolate_sources(req: &ExecRequest) -> Result<(String, String), KernelError> {
    let files = serde_json::to_string(&req.workspace_files).map_err(json_failure)?;
    let main = ISOLATE_TEMPLATE.replace(FILES_PLACEHOLDER, &files);
    let user = format!(
        "export default async function(fs, files, console) {{\n{}\n}}\n",
        req.code
    );
    Ok((main, user))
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

fn exec_request(url: &str) -> Result<Request, KernelError> {
    Request::new(url, Method::Get).map_err(worker_failure)
}

fn container_request(req: &ExecRequest) -> Result<Request, KernelError> {
    let command = ContainerCommand {
        session_id: &req.session_id,
        command: &req.code,
        workspace_files: &req.workspace_files,
        timeout_ms: req.timeout_ms,
    };
    let body = serde_json::to_string(&command).map_err(json_failure)?;
    let headers = Headers::new();
    headers
        .set("content-type", "application/json")
        .map_err(worker_failure)?;
    let mut init = RequestInit::new();
    init.with_method(Method::Post);
    init.with_headers(headers);
    init.with_body(Some(JsValue::from_str(&body)));
    Request::new_with_init(CONTAINER_URL, &init).map_err(worker_failure)
}

fn container_target(binding: &JsValue, session_id: &str) -> Result<JsValue, KernelError> {
    match function(binding, "idFromName") {
        Ok(id_from_name) => {
            let id = id_from_name
                .call1(binding, &JsValue::from_str(session_id))
                .map_err(js_failure)?;
            call(binding, "get", &Array::of1(&id))
        }
        Err(_) => Ok(binding.clone()),
    }
}

async fn response_text(response: &JsValue) -> Result<String, KernelError> {
    let value = await_js(call(response, "text", &Array::new())?).await?;
    value.as_string().ok_or_else(|| {
        KernelError::plugin("exec_response", "sandbox returned a non-text response")
    })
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
    pub fn new(env: Env) -> Self {
        Self { env }
    }

    async fn run_isolate(&self, req: ExecRequest) -> Result<ExecResult, KernelError> {
        let (main, user) = isolate_sources(&req)?;
        let env = JsValue::from(self.env.clone());
        let loader = lookup_binding(&env, LOADER_BINDING)?;
        let options = loader_options(&main, &user)?;
        let worker = match await_js(call(&loader, "load", &Array::of1(&options))?).await {
            Ok(worker) => worker,
            Err(err) => return Ok(error_exec_result(err.to_string(), ISOLATE_BACKEND)),
        };
        let entry = await_js(call(&worker, "getEntrypoint", &Array::new())?).await?;
        let request = exec_request(EXEC_URL)?;
        let request = JsValue::from(request.inner().to_owned());
        let response = match await_js(call(&entry, "fetch", &Array::of1(&request))?).await {
            Ok(resp) => resp,
            Err(err) => return Ok(error_exec_result(err.to_string(), ISOLATE_BACKEND)),
        };
        parse_result(&response_text(&response).await?, ISOLATE_BACKEND)
    }

    async fn run_container(&self, req: ExecRequest) -> Result<ExecResult, KernelError> {
        let env = JsValue::from(self.env.clone());
        let Ok(binding) = lookup_binding(&env, CONTAINER_BINDING) else {
            return Ok(crate::shell_cf::run(&req));
        };
        let target = container_target(&binding, &req.session_id)?;
        let request = container_request(&req)?;
        let request = JsValue::from(request.inner().to_owned());
        let response = await_js(call(&target, "fetch", &Array::of1(&request))?).await?;
        parse_result(&response_text(&response).await?, CONTAINER_BACKEND)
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
            let result = if is_shell(&req.language) || req.backend == ExecBackendHint::Container {
                plugin.run_container(req).await?
            } else if is_javascript(&req.language) {
                plugin.run_isolate(req).await?
            } else {
                let lang = req.language;
                error_exec_result(
                    format!(
                        "Cloudflare sandbox runs JavaScript (language: \"js\") via code_exec or shell commands (ls, cat, grep, find, head, tail, wc, echo, ...) via run_command. Unsupported language: {lang}"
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
            tracing::debug!(plugin = PLUGIN_ID, "mounted");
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