use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use crate::workspace_broker::{self, View};
use js_sys::{Array, Object, Promise, Uint8Array};
use nacho_contracts::exec::{ExecRequest, ExecResult, ExecWorkspaceReq, ExecWorkspaceRes};
use nacho_kernel::KernelError;
use serde::Deserialize;
use serde_json::{Value, json};
use wasm_bindgen::JsValue;
use wasm_bindgen::closure::Closure;
use worker::{Headers, Method, Request, RequestInit};

use crate::container_cf::{await_js, call_js, lookup_binding};
use crate::workspace_ops;

use super::{
    CfExecRouterPlugin, EXEC_URL, LOADER_BINDING, error_exec_result, json_failure, plugin_err, set,
};

const ISOLATE_JS_MODULE: &str = "nacho-isolate.js";
const ISOLATE_WASM_MODULE: &str = "nacho-isolate.wasm";
const ISOLATE_WASM: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/nacho_cf_isolate.wasm"));

static ISOLATE_WORKER_ID: OnceLock<String> = OnceLock::new();

thread_local! {
    static ISOLATE_CODE_CALLBACK: Closure<dyn FnMut() -> JsValue> = Closure::wrap(Box::new(|| {
        match isolate_loader_options() {
            Ok(options) => Promise::resolve(&options).into(),
            Err(err) => Promise::reject(&JsValue::from_str(&err.to_string())).into(),
        }
    }) as Box<dyn FnMut() -> JsValue>);
}

const ISOLATE_JS: &str = r#"import wasmModule from "./nacho-isolate.wasm";
let runtimePromise;
async function runtime() {
  if (!runtimePromise) {
    runtimePromise = WebAssembly.instantiate(wasmModule).then((value) => value.instance || value);
  }
  return runtimePromise;
}
let encoder;
let decoder;
function callWasm(instance, name, request) {
  encoder = encoder || new TextEncoder();
  decoder = decoder || new TextDecoder();
  const bytes = encoder.encode(JSON.stringify(request));
  const ptr = instance.exports.alloc(bytes.length);
  new Uint8Array(instance.exports.memory.buffer, ptr, bytes.length).set(bytes);
  const outPtr = instance.exports[name](ptr, bytes.length);
  instance.exports.dealloc(ptr, bytes.length);
  const outLen = Number(instance.exports.last_len());
  const outBytes = new Uint8Array(instance.exports.memory.buffer, outPtr, outLen);
  const text = decoder.decode(outBytes);
  instance.exports.dealloc(outPtr, outLen);
  return JSON.parse(text);
}
async function fetchNetwork(request) {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), 60000);
  try {
    const headers = new Headers();
    headers.set("user-agent", request.user_agent || "nacho-cf-curl/1.0");
    for (const [key, value] of request.headers || []) {
      headers.set(key, value);
    }
    const init = { method: request.method || "GET", headers, signal: controller.signal };
    if (request.body !== null && request.body !== undefined) {
      init.body = request.body;
    }
    const response = await fetch(request.url, init);
    const body = request.head_only ? "" : await response.text();
    clearTimeout(timer);
    return { status: response.status, headers: [...response.headers.entries()], body, error: null, error_code: 0 };
  } catch (error) {
    clearTimeout(timer);
    const message = String(error && error.message ? error.message : error);
    const timedOut = message.toLowerCase().includes("abort") || message.toLowerCase().includes("timeout");
    return { status: 0, headers: [], body: "", error: timedOut ? "request timed out" : message, error_code: timedOut ? 28 : 7 };
  }
}
async function runShell(request) {
  const instance = await runtime();
  let networkCache = Array.isArray(request.network_cache) ? request.network_cache : [];
  for (let step = 0; step < 48; step++) {
    const response = callWasm(instance, "run_shell", { ...request, network_cache: networkCache });
    if (response.status === "need_network") {
      const fetched = await fetchNetwork(response.network);
      networkCache = [...(response.network_cache || []), fetched];
      continue;
    }
    response.network_cache = networkCache;
    return response;
  }
  return { status: "error", needs_container: "network loop limit exceeded", network_cache: networkCache };
}
export default {
  async fetch(request) {
    const body = await request.json();
    const result = await runShell(body);
    return Response.json(result);
  },
};
"#;

pub(super) struct ShellOutcome {
    pub(super) result: ExecResult,
    pub(super) missing_command: Option<String>,
}

pub(super) enum ShellIsolateOutcome {
    Done(ShellOutcome),
    NeedsContainer(String),
}

#[derive(Clone, Copy)]
pub(super) struct ShellRunFlags {
    pub abort_on_missing: bool,
    pub check_container: bool,
}

#[derive(Deserialize)]
struct ShellOutcomeRpc {
    result: ExecResult,
    missing_command: Option<String>,
}

fn isolate_worker_id() -> &'static str {
    ISOLATE_WORKER_ID
        .get_or_init(|| {
            workspace_ops::dynamic_worker_id(
                "nacho-isolate",
                &[
                    super::COMPATIBILITY_DATE.as_bytes(),
                    ISOLATE_JS.as_bytes(),
                    ISOLATE_WASM,
                ],
            )
        })
        .as_str()
}

fn isolate_loader_options() -> Result<JsValue, KernelError> {
    let modules = Object::new();
    set(&modules, ISOLATE_JS_MODULE, &JsValue::from_str(ISOLATE_JS))?;
    let wasm = Object::new();
    let buffer = Uint8Array::from(ISOLATE_WASM).buffer();
    set(&wasm, "wasm", &buffer.into())?;
    set(&modules, ISOLATE_WASM_MODULE, &wasm.into())?;
    let options = Object::new();
    set(
        &options,
        "compatibilityDate",
        &JsValue::from_str(super::COMPATIBILITY_DATE),
    )?;
    set(
        &options,
        "mainModule",
        &JsValue::from_str(ISOLATE_JS_MODULE),
    )?;
    set(&options, "modules", &modules.into())?;
    Ok(options.into())
}

fn isolate_json_request(body: &str) -> Result<Request, KernelError> {
    let headers = Headers::new();
    headers
        .set("content-type", "application/json")
        .map_err(|e| plugin_err("exec_worker", e.to_string()))?;
    let mut init = RequestInit::new();
    init.with_method(Method::Post);
    init.with_headers(headers);
    init.with_body(Some(JsValue::from_str(body)));
    Request::new_with_init(EXEC_URL, &init).map_err(|e| plugin_err("exec_worker", e.to_string()))
}

async fn isolate_fetch(entry: &JsValue, body: &Value) -> Result<Value, KernelError> {
    let raw = serde_json::to_string(body).map_err(json_failure)?;
    let request = isolate_json_request(&raw)?;
    let request_js = JsValue::from(request.inner().to_owned());
    let response = await_js(
        call_js(entry, "fetch", &Array::of1(&request_js))
            .map_err(|e| plugin_err("exec_javascript", e))?,
    )
    .await
    .map_err(|e| plugin_err("exec_javascript", e))?;
    let text_js = await_js(
        call_js(&response, "text", &Array::new()).map_err(|e| plugin_err("exec_response", e))?,
    )
    .await
    .map_err(|e| plugin_err("exec_response", e))?;
    let text = text_js
        .as_string()
        .ok_or_else(|| plugin_err("exec_response", "isolate returned non-text response"))?;
    serde_json::from_str(&text).map_err(json_failure)
}

impl CfExecRouterPlugin {
    async fn isolate_entry(&self) -> Result<JsValue, KernelError> {
        let env = JsValue::from(self.env.clone());
        let loader =
            lookup_binding(&env, LOADER_BINDING).map_err(|e| plugin_err("binding_missing", e))?;
        let id = JsValue::from_str(isolate_worker_id());
        let worker_val = ISOLATE_CODE_CALLBACK
            .with(|cb| call_js(&loader, "get", &Array::of2(&id, cb.as_ref())))
            .map_err(|e| plugin_err("exec_javascript", e))?;
        let worker = await_js(worker_val)
            .await
            .map_err(|e| plugin_err("exec_javascript", e))?;
        await_js(
            call_js(&worker, "getEntrypoint", &Array::new())
                .map_err(|e| plugin_err("exec_javascript", e))?,
        )
        .await
        .map_err(|e| plugin_err("exec_javascript", e))
    }

    pub(super) async fn run_shell_isolate(
        &self,
        req: &ExecRequest,
        flags: ShellRunFlags,
    ) -> Result<ShellIsolateOutcome, KernelError> {
        let ctx = self.mounted_ctx().ok_or_else(|| {
            plugin_err(
                "workspace_unavailable",
                "Workspace service is not available on this runtime.",
            )
        })?;
        let entry = self.isolate_entry().await?;
        if flags.check_container {
            let plan = isolate_fetch(&entry, &json!({"command":req.code,"classify":true})).await?;
            if let Some(reason) = plan["needs_container"].as_str() {
                return Ok(ShellIsolateOutcome::NeedsContainer(reason.into()));
            }
        }
        let view = View::open(&self.broker, &self.env, &ctx, &req.session_id).await?;
        let sizes = view.sizes().await?;
        let keys = sizes.keys().cloned().collect();
        let files = BTreeMap::new();
        ShellLoop {
            view,
            entry,
            command: req.code.clone(),
            keys,
            sizes,
            files,
            network_cache: Value::Array(Vec::new()),
            requested: BTreeSet::new(),
            flags,
        }
        .run()
        .await
    }

    pub(super) async fn handle_workspace(
        &self,
        mut request: ExecWorkspaceReq,
    ) -> Result<ExecWorkspaceRes, KernelError> {
        let ctx = self
            .mounted_ctx()
            .ok_or_else(|| plugin_err("workspace", "Not mounted"))?;
        let id = self.workspace_session_id(&request.session_id).await;
        workspace_broker::normalize(&mut request)?;
        let _guard = self.lock_session(&id).await;
        View::open(&self.broker, &self.env, &ctx, &id)
            .await?
            .dispatch(&request)
            .await
    }
}

struct ShellLoop<'a> {
    view: View<'a>,
    entry: JsValue,
    command: String,

    keys: Vec<String>,
    sizes: BTreeMap<String, usize>,
    files: BTreeMap<String, String>,
    network_cache: Value,
    requested: BTreeSet<String>,
    flags: ShellRunFlags,
}

impl ShellLoop<'_> {
    async fn run(mut self) -> Result<ShellIsolateOutcome, KernelError> {
        for _ in 0..16 {
            match self.step().await {
                Err(e) if self.flags.abort_on_missing && workspace_broker::unsupported_text(&e) => {
                    return Ok(ShellIsolateOutcome::NeedsContainer(
                        "non-text or large input".into(),
                    ));
                }
                Err(e) => return Err(e),
                Ok(Some(outcome)) => return Ok(outcome),
                Ok(None) => {}
            }
        }
        Err(plugin_err(
            "isolate_shell",
            "isolate shell did not converge",
        ))
    }

    async fn step(&mut self) -> Result<Option<ShellIsolateOutcome>, KernelError> {
        let body = json!({
            "kind": "shell",
            "command": self.command,
            "keys": self.keys,
            "sizes": self.sizes,
            "files": self.files,
            "abort_on_missing": self.flags.abort_on_missing,
            "network_cache": self.network_cache,
        });
        let response = isolate_fetch(&self.entry, &body).await?;
        if let Some(cache) = response.get("network_cache") {
            self.network_cache = cache.clone();
        }
        match response
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or_default()
        {
            "needs_container" => {
                let reason = response
                    .get("needs_container")
                    .and_then(Value::as_str)
                    .unwrap_or("unsupported")
                    .to_owned();
                Ok(Some(ShellIsolateOutcome::NeedsContainer(reason)))
            }
            "need_files" => {
                if load_missing_files(&self.view, &response, &mut self.requested, &mut self.files)
                    .await?
                {
                    return Ok(None);
                }
                Ok(Some(ShellIsolateOutcome::Done(ShellOutcome {
                    result: error_exec_result(
                        "cf-shell: failed to load workspace files".to_owned(),
                        "cf-shell",
                    ),
                    missing_command: None,
                })))
            }
            "done" => Ok(Some(parse_shell_done(&response)?)),
            other => Err(plugin_err(
                "isolate_shell",
                format!("unexpected isolate shell status: {other}"),
            )),
        }
    }
}

async fn load_missing_files(
    view: &View<'_>,
    response: &Value,
    requested: &mut BTreeSet<String>,
    files: &mut BTreeMap<String, String>,
) -> Result<bool, KernelError> {
    let Some(missing) = response.get("missing_files").and_then(Value::as_array) else {
        return Ok(false);
    };
    let mut loaded = false;
    for path in missing.iter().filter_map(Value::as_str) {
        if !requested.insert(path.to_owned()) {
            continue;
        }
        if let Some(content) = view.read(path).await? {
            if files.values().map(String::len).sum::<usize>() + content.len() > 4 * 1024 * 1024 {
                return Err(plugin_err(
                    "workspace_limit",
                    "Narrow the shell input to 4 MiB",
                ));
            }
            files.insert(path.to_owned(), content);
            loaded = true;
        }
    }
    Ok(loaded)
}

fn parse_shell_done(response: &Value) -> Result<ShellIsolateOutcome, KernelError> {
    let Some(outcome) = response.get("outcome").cloned() else {
        return Err(plugin_err(
            "isolate_shell",
            "isolate shell response missing outcome",
        ));
    };
    let parsed: ShellOutcomeRpc = serde_json::from_value(outcome).map_err(json_failure)?;
    Ok(ShellIsolateOutcome::Done(ShellOutcome {
        result: parsed.result,
        missing_command: parsed.missing_command,
    }))
}
