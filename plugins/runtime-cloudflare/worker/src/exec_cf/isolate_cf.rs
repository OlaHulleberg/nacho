use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use js_sys::{Array, Object, Promise, Uint8Array};
use nacho_contracts::exec::{ExecRequest, ExecResult, ExecWorkspaceReq, ExecWorkspaceRes};
use nacho_contracts::services;
use nacho_contracts::storage::{
    KvDeleteReq, KvGetReq, KvGetRes, KvListHashesReq, KvListHashesRes, KvListKeysReq,
    KvListKeysRes, KvListPageReq, KvListPageRes, KvListSizesReq, KvListSizesRes, KvPutReq,
};
use nacho_contracts::workspace::FileFingerprint;
use nacho_kernel::{Context, KernelError};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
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
    pub(super) cwd: String,
    pub(super) env: BTreeMap<String, String>,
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
    cwd: String,
    env: BTreeMap<String, String>,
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

async fn storage_call<Req: Serialize, Res: DeserializeOwned>(
    ctx: &Context,
    method: &str,
    request: &Req,
) -> Result<Res, KernelError> {
    let payload = nacho_kernel::Payload::json(request)?;
    let output = ctx.call_service(services::STORAGE, method, payload).await?;
    output.parse_json()
}

fn vfs_namespace(session_id: &str) -> String {
    format!("vfs:{session_id}")
}

async fn read_vfs_file(
    ctx: &Context,
    session_id: &str,
    path: &str,
) -> Result<Option<String>, KernelError> {
    let request = KvGetReq {
        namespace: vfs_namespace(session_id),
        key: path.to_owned(),
    };
    let res: KvGetRes = storage_call(ctx, "kv_get", &request).await?;
    Ok(res
        .value
        .and_then(|value| value.as_str().map(str::to_owned)))
}

async fn write_vfs_file(
    ctx: &Context,
    session_id: &str,
    path: &str,
    content: String,
) -> Result<(), KernelError> {
    let request = KvPutReq {
        namespace: vfs_namespace(session_id),
        key: path.to_owned(),
        value: Value::String(content),
    };
    let _: Value = storage_call(ctx, "kv_put", &request).await?;
    Ok(())
}

async fn delete_vfs_file(ctx: &Context, session_id: &str, path: &str) -> Result<(), KernelError> {
    let request = KvDeleteReq {
        namespace: vfs_namespace(session_id),
        key: path.to_owned(),
    };
    let _: Value = storage_call(ctx, "kv_delete", &request).await?;
    Ok(())
}

async fn vfs_keys(
    ctx: &Context,
    session_id: &str,
    prefix: &str,
) -> Result<Vec<String>, KernelError> {
    let mut keys = Vec::new();
    let mut after = None;
    loop {
        let request = KvListKeysReq {
            namespace: vfs_namespace(session_id),
            prefix: prefix.to_owned(),
            after: after.clone(),
            limit: Some(1024),
        };
        let response: KvListKeysRes = storage_call(ctx, "kv_list_keys", &request).await?;
        keys.extend(response.keys);
        match response.next {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    Ok(keys)
}

async fn vfs_sizes(
    ctx: &Context,
    session_id: &str,
) -> Result<BTreeMap<String, usize>, KernelError> {
    let mut sizes = BTreeMap::new();
    let mut after = None;
    loop {
        let request = KvListSizesReq {
            namespace: vfs_namespace(session_id),
            prefix: String::new(),
            after: after.clone(),
            limit: Some(1024),
        };
        let response: KvListSizesRes = storage_call(ctx, "kv_list_sizes", &request).await?;
        sizes.extend(
            response
                .entries
                .into_iter()
                .map(|entry| (entry.key, entry.size_bytes)),
        );
        match response.next {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    Ok(sizes)
}

async fn vfs_page(
    ctx: &Context,
    session_id: &str,
    after: Option<String>,
) -> Result<(BTreeMap<String, String>, Option<String>), KernelError> {
    let request = KvListPageReq {
        namespace: vfs_namespace(session_id),
        prefix: String::new(),
        after,
        limit: Some(32),
    };
    let response: KvListPageRes = storage_call(ctx, "kv_list_page", &request).await?;
    let files = response
        .entries
        .into_iter()
        .filter_map(|entry| {
            entry
                .value
                .as_str()
                .map(|text| (entry.key, text.to_owned()))
        })
        .collect();
    Ok((files, response.next))
}

async fn vfs_fingerprints_scan(
    ctx: &Context,
    session_id: &str,
) -> Result<BTreeMap<String, FileFingerprint>, KernelError> {
    let mut fingerprints = BTreeMap::new();
    let mut after = None;
    loop {
        let request = KvListHashesReq {
            namespace: vfs_namespace(session_id),
            prefix: String::new(),
            after,
            limit: Some(256),
        };
        let response: KvListHashesRes = storage_call(ctx, "kv_list_hashes", &request).await?;
        for entry in response.entries {
            fingerprints.insert(
                entry.key,
                FileFingerprint {
                    sha256: entry.sha256,
                    size: entry.size_bytes,
                },
            );
        }
        match response.next {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    Ok(fingerprints)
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
        cwd: String,
        env_vars: BTreeMap<String, String>,
        flags: ShellRunFlags,
    ) -> Result<ShellIsolateOutcome, KernelError> {
        let ctx = self.mounted_ctx().ok_or_else(|| {
            plugin_err(
                "workspace_unavailable",
                "Workspace service is not available on this runtime.",
            )
        })?;
        let files = req.workspace_files.clone();
        let (keys, sizes) = if req.workspace_deferred {
            let keys = vfs_keys(&ctx, &req.session_id, "").await?;
            let sizes = vfs_sizes(&ctx, &req.session_id).await?;
            (keys, sizes)
        } else {
            let keys = files.keys().cloned().collect::<Vec<_>>();
            let sizes = files
                .iter()
                .map(|(path, content)| (path.clone(), content.len()))
                .collect();
            (keys, sizes)
        };
        let entry = self.isolate_entry().await?;
        ShellLoop {
            ctx,
            entry,
            session_id: req.session_id.clone(),
            command: req.code.clone(),
            cwd,
            env_vars,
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

    async fn vfs_fingerprints_cached(
        &self,
        ctx: &Context,
        session: &str,
    ) -> Result<ExecWorkspaceRes, KernelError> {
        let version = crate::storage_do::vfs_version(&self.sql, session).ok();
        if let Some(version) = version {
            let cached = self
                .fingerprints
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(session, version);
            if let Some(fingerprints) = cached {
                return Ok(ExecWorkspaceRes {
                    fingerprints,
                    ..ExecWorkspaceRes::default()
                });
            }
        }
        let fingerprints = vfs_fingerprints_scan(ctx, session).await?;
        if let Some(version) = version
            && crate::storage_do::vfs_version(&self.sql, session).ok() == Some(version)
        {
            self.fingerprints
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .put(session.to_owned(), version, fingerprints.clone());
        }
        Ok(ExecWorkspaceRes {
            fingerprints,
            ..ExecWorkspaceRes::default()
        })
    }

    pub(super) async fn handle_workspace(
        &self,
        request: ExecWorkspaceReq,
    ) -> Result<ExecWorkspaceRes, KernelError> {
        let ctx = self.mounted_ctx().ok_or_else(|| {
            plugin_err(
                "workspace_unavailable",
                "Workspace service is not available on this runtime.",
            )
        })?;
        let session = self.workspace_session_id(&request.session_id).await;
        if let Some(reply) = self.mirror_read(&ctx, &session, &request.op).await {
            return reply;
        }
        let mutating = matches!(
            request.op.as_str(),
            "write_file" | "edit_file" | "delete_file" | "commit"
        );
        let _owner = if mutating {
            Some(self.lock_session(&session).await)
        } else {
            None
        };
        if crate::workspace_broker::status(&self.broker, &session)
            .map_err(|e| plugin_err("workspace_owner", e))?
            .owner_kind
            != "isolate"
        {
            return self.remote_files(&ctx, &session, &request).await;
        }
        Self::dispatch_isolate_workspace(&ctx, &session, &request).await
    }

async fn dispatch_isolate_workspace(
    ctx: &Context,
    session: &str,
    request: &ExecWorkspaceReq,
) -> Result<ExecWorkspaceRes, KernelError> {
    match request.op.as_str() {
        "write_file" => workspace_write_file(ctx, session, request).await,
        "edit_file" => workspace_edit_file(ctx, session, request).await,
        "delete_file" => workspace_delete_file(ctx, session, request).await,
        "stat" => workspace_stat(ctx, session, request).await,
        "read_file" => workspace_read_file(ctx, session, request).await,
        "read_files" => workspace_read_files(ctx, session, request).await,
        "list_files" => workspace_list_files(ctx, session, request).await,
        "commit" => workspace_commit(ctx, session, request).await,
        other => Err(plugin_err("unknown_method", other)),
    }
}

    async fn mirror_read(
        &self,
        ctx: &Context,
        session: &str,
        op: &str,
    ) -> Option<Result<ExecWorkspaceRes, KernelError>> {
        Some(match op {
            "snapshot" => workspace_snapshot(ctx, session).await,
            "fingerprints" => self.vfs_fingerprints_cached(ctx, session).await,
            "file_sizes" | "file_sizes_uncached" => workspace_file_sizes(ctx, session).await,
            _ => return None,
        })
    }

    async fn remote_files(
        &self,
        ctx: &Context,
        id: &str,
        q: &ExecWorkspaceReq,
    ) -> Result<ExecWorkspaceRes, KernelError> {
        if q.op != "read_files" {
            return crate::workspace_broker::owner_file(
                &self.broker,
                (&self.env, ctx),
                id,
                q,
                None,
            )
            .await;
        }
        workspace_ops::validate_workspace_paths(&q.paths)?;
        let mut out = ExecWorkspaceRes::default();
        for path in &q.paths {
            let read = ExecWorkspaceReq {
                op: "read_file".into(),
                path: Some(path.clone()),
                ..Default::default()
            };
            if let Some(text) =
                crate::workspace_broker::owner_file(&self.broker, (&self.env, ctx), id, &read, None)
                    .await?
                    .content
            {
                out.files.insert(path.clone(), text);
            }
        }
        Ok(out)
    }
}

struct ShellLoop {
    ctx: Context,
    entry: JsValue,
    session_id: String,
    command: String,
    cwd: String,
    env_vars: BTreeMap<String, String>,
    keys: Vec<String>,
    sizes: BTreeMap<String, usize>,
    files: BTreeMap<String, String>,
    network_cache: Value,
    requested: BTreeSet<String>,
    flags: ShellRunFlags,
}

impl ShellLoop {
    async fn run(mut self) -> Result<ShellIsolateOutcome, KernelError> {
        for _ in 0..16 {
            if let Some(outcome) = self.step().await? {
                return Ok(outcome);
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
            "cwd": self.cwd,
            "env": self.env_vars,
            "keys": self.keys,
            "sizes": self.sizes,
            "files": self.files,
            "abort_on_missing": self.flags.abort_on_missing,
            "network_cache": self.network_cache,
            "check_container": self.flags.check_container,
        });
        let response = isolate_fetch(&self.entry, &body).await?;
        self.flags.check_container = false;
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
                if load_missing_files(
                    &self.ctx,
                    &self.session_id,
                    &response,
                    &mut self.requested,
                    &mut self.files,
                )
                .await?
                {
                    return Ok(None);
                }
                Ok(Some(ShellIsolateOutcome::Done(ShellOutcome {
                    result: error_exec_result(
                        "cf-shell: failed to load workspace files".to_owned(),
                        "cf-shell",
                    ),
                    cwd: String::new(),
                    env: BTreeMap::new(),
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
    ctx: &Context,
    session_id: &str,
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
        if let Some(content) = read_vfs_file(ctx, session_id, path).await? {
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
        cwd: parsed.cwd,
        env: parsed.env,
        missing_command: parsed.missing_command,
    }))
}

async fn workspace_read_file(
    ctx: &Context,
    session: &str,
    request: &ExecWorkspaceReq,
) -> Result<ExecWorkspaceRes, KernelError> {
    let path = request.path.as_deref().unwrap_or_default();
    workspace_ops::validate_workspace_path(path)?;
    let content = read_vfs_file(ctx, session, path).await?;
    workspace_ops::read_file_response(path, content.as_deref(), request.start_line, request.end_line)
}

async fn workspace_write_file(
    ctx: &Context,
    session: &str,
    request: &ExecWorkspaceReq,
) -> Result<ExecWorkspaceRes, KernelError> {
    let path = request.path.as_deref().unwrap_or_default();
    let content = request.content.clone().unwrap_or_default();
    workspace_ops::validate_workspace_path(path)?;
    let previous = read_vfs_file(ctx, session, path).await?.unwrap_or_default();
    let response = workspace_ops::write_file_response(path, &previous, &content)?;
    drop(previous);
    write_vfs_file(ctx, session, path, content).await?;
    Ok(response)
}

async fn workspace_edit_file(
    ctx: &Context,
    session: &str,
    request: &ExecWorkspaceReq,
) -> Result<ExecWorkspaceRes, KernelError> {
    let path = request.path.as_deref().unwrap_or_default();
    workspace_ops::validate_workspace_path(path)?;
    let Some(current) = read_vfs_file(ctx, session, path).await? else {
        return Err(plugin_err(
            "file_not_found",
            format!("file not found: {path}"),
        ));
    };
    let old_text = request.old_text.as_deref().unwrap_or_default();
    let new_text = request.new_text.as_deref().unwrap_or_default();
    let response = workspace_ops::edit_file_response(path, &current, old_text, new_text)?;
    drop(current);
    if let Some(updated) = response.content.clone() {
        write_vfs_file(ctx, session, path, updated).await?;
    }
    Ok(response)
}

async fn workspace_delete_file(
    ctx: &Context,
    session: &str,
    request: &ExecWorkspaceReq,
) -> Result<ExecWorkspaceRes, KernelError> {
    let path = request.path.as_deref().unwrap_or_default();
    workspace_ops::validate_workspace_path(path)?;
    delete_vfs_file(ctx, session, path).await?;
    Ok(ExecWorkspaceRes::default())
}

async fn workspace_read_files(
    ctx: &Context,
    session: &str,
    request: &ExecWorkspaceReq,
) -> Result<ExecWorkspaceRes, KernelError> {
    workspace_ops::validate_workspace_paths(&request.paths)?;
    let mut files = BTreeMap::new();
    for path in &request.paths {
        if let Some(content) = read_vfs_file(ctx, session, path).await? {
            files.insert(path.clone(), content);
        }
    }
    Ok(ExecWorkspaceRes {
        files,
        ..ExecWorkspaceRes::default()
    })
}

async fn workspace_list_files(
    ctx: &Context,
    session: &str,
    request: &ExecWorkspaceReq,
) -> Result<ExecWorkspaceRes, KernelError> {
    let keys = vfs_keys(ctx, session, &request.prefix).await?;
    Ok(workspace_ops::list_files_response(keys, &request.prefix))
}

async fn workspace_snapshot(
    ctx: &Context,
    session: &str,
) -> Result<ExecWorkspaceRes, KernelError> {
    let mut files = BTreeMap::new();
    let mut after = None;
    loop {
        let (page, next) = vfs_page(ctx, session, after).await?;
        files.extend(page);
        match next {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    workspace_ops::snapshot_response(files)
}

async fn workspace_file_sizes(
    ctx: &Context,
    session: &str,
) -> Result<ExecWorkspaceRes, KernelError> {
    let sizes = vfs_sizes(ctx, session).await?;
    workspace_ops::file_sizes_response(sizes)
}

async fn workspace_commit(
    ctx: &Context,
    session: &str,
    request: &ExecWorkspaceReq,
) -> Result<ExecWorkspaceRes, KernelError> {
    use workspace_ops::CommitAction;

    workspace_ops::validate_commit_paths(&request.files, &request.deleted_files)?;
    let mut response = ExecWorkspaceRes::default();
    let writes = request.files.iter().map(|(path, text)| (path, Some(text)));
    let deletes = request.deleted_files.iter().map(|path| (path, None));
    for (path, desired) in writes.chain(deletes) {
        let action = if let Some(expected) = request.expected_hashes.get(path) {
            let current = read_vfs_file(ctx, session, path).await?;
            workspace_ops::commit_action(
                current.as_deref(),
                desired.map(String::as_str),
                expected.as_deref(),
            )
        } else {
            CommitAction::Apply
        };
        if action == CommitAction::Conflict {
            continue;
        }
        if let Some(content) = desired {
            if action == CommitAction::Apply {
                write_vfs_file(ctx, session, path, content.clone()).await?;
            }
            response.modified.push(path.clone());
        } else {
            if action == CommitAction::Apply {
                delete_vfs_file(ctx, session, path).await?;
            }
            response.deleted.push(path.clone());
        }
    }
    Ok(response)
}

async fn workspace_stat(
    ctx: &Context,
    session: &str,
    request: &ExecWorkspaceReq,
) -> Result<ExecWorkspaceRes, KernelError> {
    let mut out = ExecWorkspaceRes::default();
    let path = request.path.as_deref().unwrap_or_default();
    workspace_ops::validate_workspace_path(path)?;
    if let Some(text) = read_vfs_file(ctx, session, path).await? {
        out.file_sizes.insert(path.into(), text.len());
    }
    Ok(out)
}
