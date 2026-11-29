use std::collections::BTreeMap;

use js_sys::{Array, Function, Promise, Reflect};
use nacho_contracts::exec::{ExecRequest, ExecResult, RepoHydration};
use nacho_contracts::runtime::{ComputeState, ComputeStatus};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use worker::{Env, Headers, Method, Request, RequestInit};

use crate::stream_cf::StreamHub;

pub const CONTAINER_BINDING: &str = "SANDBOX_CONTAINER";
pub const CONTAINER_BACKEND: &str = "cf-container";

const CONTAINER_BASE_URL: &str = "https://sandbox.internal";

#[derive(Serialize)]
struct HydrateBody<'a> {
    session_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    remote_url: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    branch: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    commit: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bundle_base64: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    patch: Option<&'a str>,
    files: &'a BTreeMap<String, String>,
}

#[derive(Serialize)]
struct SyncBody<'a> {
    files: &'a BTreeMap<String, String>,
    deleted_files: Vec<String>,
}

#[derive(Serialize)]
struct ContainerExecBody<'a> {
    session_id: &'a str,
    command: &'a str,
    cwd: &'a str,
    timeout_ms: u64,
    env: &'a BTreeMap<String, String>,
}

#[derive(Deserialize, Default)]
struct SandboxStatusPayload {
    #[serde(default)]
    state: String,
    #[serde(default)]
    instance_size: Option<String>,
    #[serde(default)]
    hydrated: bool,
    #[serde(default)]
    detail: Option<String>,
}

pub async fn is_available(env: &Env, session_id: &str) -> bool {
    if !has_container_binding(env) {
        return false;
    }
    status(env, session_id).await.state != ComputeState::IsolateOnly
}

pub fn has_container_binding(env: &Env) -> bool {
    let val = JsValue::from(env.clone());
    lookup_binding(&val, CONTAINER_BINDING).is_ok()
}

pub fn lookup_binding(env: &JsValue, name: &str) -> Result<JsValue, String> {
    let value = Reflect::get(env, &JsValue::from_str(name)).map_err(|e| js_message(&e))?;
    if value.is_undefined() || value.is_null() {
        return Err(format!("missing binding: {name}"));
    }
    Ok(value)
}

pub fn js_message(value: &JsValue) -> String {
    if let Some(message) = value.as_string() {
        return message;
    }
    if let Ok(msg) = Reflect::get(value, &JsValue::from_str("message"))
        && let Some(text) = msg.as_string()
        && !text.trim().is_empty()
    {
        return text;
    }
    if let Ok(stack) = Reflect::get(value, &JsValue::from_str("stack"))
        && let Some(text) = stack.as_string()
        && !text.trim().is_empty()
    {
        return text;
    }
    "javascript interop error".to_owned()
}

pub async fn await_js(value: JsValue) -> Result<JsValue, String> {
    match value.dyn_into::<Promise>() {
        Ok(promise) => JsFuture::from(promise).await.map_err(|e| js_message(&e)),
        Err(value) => Ok(value),
    }
}

pub fn call_js(target: &JsValue, name: &str, args: &Array) -> Result<JsValue, String> {
    let func = Reflect::get(target, &JsValue::from_str(name))
        .map_err(|e| js_message(&e))?
        .dyn_into::<Function>()
        .map_err(|_| format!("missing function: {name}"))?;
    func.apply(target, args).map_err(|e| js_message(&e))
}

fn container_stub(env: &Env, session_id: &str) -> Result<JsValue, String> {
    let env_js = JsValue::from(env.clone());
    let binding = lookup_binding(&env_js, CONTAINER_BINDING)?;
    match Reflect::get(&binding, &JsValue::from_str("idFromName"))
        .ok()
        .and_then(|v| v.dyn_into::<Function>().ok())
    {
        Some(id_from_name) => {
            let id = id_from_name
                .call1(&binding, &JsValue::from_str(session_id))
                .map_err(|e| js_message(&e))?;
            call_js(&binding, "get", &Array::of1(&id))
        }
        None => Ok(binding),
    }
}

fn build_request(method: Method, path: &str, body: Option<String>) -> Result<Request, String> {
    let url = format!("{CONTAINER_BASE_URL}{path}");
    let headers = Headers::new();
    let _ = headers.set("content-type", "application/json");
    let mut init = RequestInit::new();
    init.with_method(method);
    init.with_headers(headers);
    if let Some(body) = body {
        init.with_body(Some(JsValue::from_str(&body)));
    }
    Request::new_with_init(&url, &init).map_err(|e| e.to_string())
}

async fn stub_fetch(stub: &JsValue, req: Request) -> Result<JsValue, String> {
    let req_js = JsValue::from(req.inner().to_owned());
    await_js(call_js(stub, "fetch", &Array::of1(&req_js))?).await
}

async fn response_text(response: &JsValue) -> Result<String, String> {
    let val = await_js(call_js(response, "text", &Array::new())?).await?;
    val.as_string()
        .ok_or_else(|| "sandbox returned non-text response".to_owned())
}

pub async fn status(env: &Env, session_id: &str) -> ComputeStatus {
    let Ok(stub) = container_stub(env, session_id) else {
        return ComputeStatus {
            session_id: session_id.to_owned(),
            runtime_id: "cloudflare".to_owned(),
            state: ComputeState::IsolateOnly,
            tier: Some("isolate".to_owned()),
            instance_size: None,
            detail: Some("Zero-container isolate (container binding not enabled)".to_owned()),
            can_sleep: false,
            can_pull_changes: true,
        };
    };
    let Ok(req) = build_request(Method::Get, "/__sandbox/status", None) else {
        return sleeping_status(session_id, None);
    };
    let Ok(resp) = stub_fetch(&stub, req).await else {
        return sleeping_status(session_id, None);
    };
    let Ok(text) = response_text(&resp).await else {
        return sleeping_status(session_id, None);
    };
    let parsed: SandboxStatusPayload = serde_json::from_str(&text).unwrap_or_default();
    let state = match parsed.state.as_str() {
        "awake" => ComputeState::Awake,
        "waking" => ComputeState::Waking,
        "isolate_only" => ComputeState::IsolateOnly,
        _ => ComputeState::Sleeping,
    };
    let awake = matches!(state, ComputeState::Awake | ComputeState::Waking);
    ComputeStatus {
        session_id: session_id.to_owned(),
        runtime_id: "cloudflare".to_owned(),
        state,
        tier: Some(if awake { "container" } else { "isolate" }.to_owned()),
        instance_size: parsed.instance_size,
        detail: parsed.detail.or_else(|| {
            Some(if parsed.hydrated {
                "Workspace hydrated".to_owned()
            } else {
                "Scales to zero when idle".to_owned()
            })
        }),
        can_sleep: awake,
        can_pull_changes: true,
    }
}

fn sleeping_status(session_id: &str, size: Option<String>) -> ComputeStatus {
    ComputeStatus {
        session_id: session_id.to_owned(),
        runtime_id: "cloudflare".to_owned(),
        state: ComputeState::Sleeping,
        tier: Some("isolate".to_owned()),
        instance_size: size,
        detail: Some("Container sleeping (wakes on build commands)".to_owned()),
        can_sleep: false,
        can_pull_changes: true,
    }
}

pub async fn sleep(env: &Env, session_id: &str) -> Result<ComputeStatus, String> {
    let stub = container_stub(env, session_id)?;
    let req = build_request(Method::Post, "/__sandbox/sleep", Some("{}".to_owned()))?;
    let _ = stub_fetch(&stub, req).await?;
    Ok(status(env, session_id).await)
}

pub async fn fetch_changes(env: &Env, session_id: &str) -> Result<Option<Value>, String> {
    let current = status(env, session_id).await;
    if current.state != ComputeState::Awake {
        return Ok(None);
    }
    let stub = container_stub(env, session_id)?;
    let req = build_request(Method::Get, "/changes", None)?;
    let resp = stub_fetch(&stub, req).await?;
    let text = response_text(&resp).await?;
    let val: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    Ok(Some(val))
}

pub async fn ensure_hydrated(
    env: &Env,
    session_id: &str,
    hydration: Option<&RepoHydration>,
    workspace_files: &BTreeMap<String, String>,
) -> Result<(), String> {
    let stub = container_stub(env, session_id)?;
    let current = status(env, session_id).await;
    let already_hydrated = current.state == ComputeState::Awake
        && current
            .detail
            .as_deref()
            .is_some_and(|d| d.contains("hydrated") || d.contains("Hydrated"));
    if !already_hydrated {
        let mut merged = workspace_files.clone();
        if let Some(h) = hydration {
            for (k, v) in &h.untracked_files {
                merged.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
        let body = HydrateBody {
            session_id,
            remote_url: hydration.and_then(|h| h.remote_url.as_deref()),
            branch: hydration.and_then(|h| h.branch.as_deref()),
            commit: hydration.and_then(|h| h.commit.as_deref()),
            bundle_base64: hydration.and_then(|h| h.bundle_base64.as_deref()),
            patch: hydration.and_then(|h| h.patch.as_deref()),
            files: &merged,
        };
        let payload = serde_json::to_string(&body).map_err(|e| e.to_string())?;
        let req = build_request(Method::Post, "/hydrate", Some(payload))?;
        let _ = stub_fetch(&stub, req).await?;
    } else if !workspace_files.is_empty() {
        let sync = SyncBody {
            files: workspace_files,
            deleted_files: Vec::new(),
        };
        let payload = serde_json::to_string(&sync).map_err(|e| e.to_string())?;
        let req = build_request(Method::Post, "/sync", Some(payload))?;
        let _ = stub_fetch(&stub, req).await?;
    }
    Ok(())
}

pub async fn exec_streaming(
    env: &Env,
    hub: &StreamHub,
    req: &ExecRequest,
    cwd: &str,
    env_vars: &BTreeMap<String, String>,
) -> Result<ExecResult, String> {
    ensure_hydrated(env, &req.session_id, req.hydration.as_ref(), &req.workspace_files).await?;
    let stub = container_stub(env, &req.session_id)?;
    let body = ContainerExecBody {
        session_id: &req.session_id,
        command: &req.code,
        cwd,
        timeout_ms: req.timeout_ms,
        env: env_vars,
    };
    let payload = serde_json::to_string(&body).map_err(|e| e.to_string())?;
    let http_req = build_request(Method::Post, "/exec/stream", Some(payload))?;
    let resp = stub_fetch(&stub, http_req).await?;
    let raw = response_text(&resp).await?;
    parse_stream_or_json(&req.session_id, &raw, hub)
}

fn parse_stream_or_json(
    session_id: &str,
    raw: &str,
    hub: &StreamHub,
) -> Result<ExecResult, String> {
    let mut final_result: Option<ExecResult> = None;
    for line in raw.lines() {
        let Some(data) = line.trim().strip_prefix("data:") else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<Value>(data.trim()) else {
            continue;
        };
        match value.get("type").and_then(Value::as_str) {
            Some("chunk") => {
                if let Some(chunk) = value.get("chunk").and_then(Value::as_str) {
                    hub.broadcast_all(&json!({
                        "type": "exec_output",
                        "session_id": session_id,
                        "stream": value.get("stream").and_then(Value::as_str).unwrap_or("stdout"),
                        "chunk": chunk,
                        "backend": CONTAINER_BACKEND,
                    }));
                }
            }
            Some("done") => {
                if let Some(res_val) = value.get("result")
                    && let Ok(mut parsed) = serde_json::from_value::<ExecResult>(res_val.clone())
                {
                    parsed.backend_used = CONTAINER_BACKEND.to_owned();
                    final_result = Some(parsed);
                }
            }
            _ => {}
        }
    }
    if let Some(res) = final_result {
        return Ok(res);
    }
    let mut parsed: ExecResult = serde_json::from_str(raw).map_err(|e| e.to_string())?;
    parsed.backend_used = CONTAINER_BACKEND.to_owned();
    Ok(parsed)
}
