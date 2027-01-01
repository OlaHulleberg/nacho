use std::collections::BTreeMap;

use nacho_contracts::runtime::{ComputeState, ComputeStatus};
use nacho_contracts::workspace_git::WorkspaceGitAccessRes;
use serde::Deserialize;

#[derive(Debug)]
pub(crate) struct ContainerError {
    pub code: String,
    pub message: String,
}

fn non_empty_error(raw: String, fallback: impl FnOnce() -> String) -> String {
    if !raw.trim().is_empty() {
        return raw;
    }
    let message = fallback();
    if message.trim().is_empty() {
        "unknown container error".to_owned()
    } else {
        message
    }
}

impl From<String> for ContainerError {
    fn from(raw: String) -> Self {
        Self {
            code: "cf_container".to_owned(),
            message: non_empty_error(raw, || "unknown container error".to_owned()),
        }
    }
}

impl From<&str> for ContainerError {
    fn from(raw: &str) -> Self {
        Self::from(raw.to_owned())
    }
}

impl From<ContainerError> for String {
    fn from(error: ContainerError) -> Self {
        error.message
    }
}

fn parse_container_error(status: u16, path: &str, body: &str) -> ContainerError {
    let parsed = serde_json::from_str::<serde_json::Value>(body).unwrap_or_default();
    let code = parsed["code"]
        .as_str()
        .filter(|code| {
            matches!(
                *code,
                "sandbox_quota_exhausted" | "sandbox_rate_limited" | "sandbox_start_failed"
            )
        })
        .unwrap_or("cf_container");
    let raw = parsed["error"]
        .as_str()
        .or_else(|| parsed.as_str())
        .unwrap_or(body);
    ContainerError {
        code: code.to_owned(),
        message: non_empty_error(raw.to_owned(), || format!("Container HTTP {status} at {path}")),
    }
}

#[derive(Deserialize, Default)]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
struct SandboxStatusPayload {
    #[serde(default)]
    state: String,
    #[serde(default)]
    instance_size: Option<String>,
    #[serde(default)]
    boot_id: Option<String>,
    #[serde(default)]
    detail: Option<String>,
}

#[derive(Debug, Clone)]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) struct ContainerProbe {
    pub status: ComputeStatus,
    pub boot_id: Option<String>,
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn parse_probe_payload(session_id: &str, text: &str) -> ContainerProbe {
    let parsed: SandboxStatusPayload = serde_json::from_str(text).unwrap_or_default();
    let status = parse_status_payload(session_id, text);
    ContainerProbe {
        status,
        boot_id: parsed.boot_id.filter(|value| !value.trim().is_empty()),
    }
}

#[cfg(target_arch = "wasm32")]
fn sleeping_status(session_id: &str, size: Option<String>) -> ComputeStatus {
    ComputeStatus {
        session_id: session_id.to_owned(),
        runtime_id: "cloudflare".to_owned(),
        state: ComputeState::Sleeping,
        tier: Some("isolate".to_owned()),
        instance_size: size,
        detail: Some("Container sleeping (wakes on build commands)".to_owned()),
        can_sleep: false,
    }
}

fn parse_status_payload(session_id: &str, text: &str) -> ComputeStatus {
    let parsed: SandboxStatusPayload = serde_json::from_str(text).unwrap_or_default();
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
        detail: parsed
            .detail
            .or_else(|| Some("Scales to zero when idle".to_owned())),
        can_sleep: awake,
    }
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn conflicting_git_var(key: &str) -> bool {
    matches!(
        key,
        "GIT_CONFIG"
            | "GIT_CONFIG_COUNT"
            | "GIT_CONFIG_PARAMETERS"
            | "GIT_CONFIG_GLOBAL"
            | "GIT_CONFIG_SYSTEM"
            | "GIT_CONFIG_NOSYSTEM"
            | "GIT_ASKPASS"
            | "SSH_ASKPASS"
            | "GIT_SSH"
            | "GIT_SSH_COMMAND"
            | "GIT_TERMINAL_PROMPT"
            | "GIT_CREDENTIAL_HELPER"
    ) || key.starts_with("GIT_CONFIG_KEY_")
        || key.starts_with("GIT_CONFIG_VALUE_")
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn merge_git_env(
    base: &BTreeMap<String, String>,
    access: Option<&WorkspaceGitAccessRes>,
) -> BTreeMap<String, String> {
    let Some(access) = access else {
        return base.clone();
    };
    if access.env.is_empty() {
        return base.clone();
    }
    let mediated = access.env.contains_key("NACHO_GIT_CAPABILITY");
    let mut env: BTreeMap<String, String> = base
        .iter()
        .filter(|(key, _)| !mediated || !conflicting_git_var(key))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    env.extend(access.env.clone());
    env
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use std::collections::BTreeMap;

    use futures_util::StreamExt;
    use js_sys::{Array, Function, Promise, Reflect};
    use nacho_contracts::exec::{ExecRequest, ExecResult};
    use nacho_contracts::runtime::{ComputeState, ComputeStatus};
    use nacho_contracts::services;
    use nacho_contracts::tools::ToolInvocation;
    use nacho_contracts::workspace_git::{
        SandboxTarget, WorkspaceGitAccessReq, WorkspaceGitAccessRes,
    };
    use nacho_kernel::{Context, KernelError, Payload};
    use serde::Serialize;
    use serde_json::Value;
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::JsFuture;
    use worker::{Env, Headers, Method, Request, RequestInit, Response, Stub};

    use super::{
        ContainerError, ContainerProbe, merge_git_env, non_empty_error, parse_container_error,
        parse_probe_payload, sleeping_status,
    };
    use crate::deadline;
    use crate::stream_cf::{ExecChunk, StreamHub};

    pub const CONTAINER_BINDING: &str = "SANDBOX_CONTAINER";
    pub const CONTAINER_BACKEND: &str = "cf-container";

    const CONTAINER_BASE_URL: &str = "https://sandbox.internal";

    pub(crate) async fn workspace_call<T: serde::de::DeserializeOwned>(
        env: &Env,
        sql: &worker::SqlStorage,
        id: &str,
        method: &str,
        body: Value,
    ) -> Result<T, ContainerError> {
        let stub = container_stub(env, id)?;
        let path = format!("/ws/v2/{method}");
        let mut req = build_request(sql, id, Method::Post, &path, Some(body.to_string()))?;
        if method == "attach" || method == "info" && body["owner_do"].is_string() {
            let headers = req.headers_mut().map_err(|e| e.to_string())?;
            headers
                .set(
                    "x-nacho-owner-do",
                    body["owner_do"].as_str().ok_or("missing owner")?,
                )
                .map_err(|e| e.to_string())?;
            headers
                .set("x-nacho-owner-epoch", &body["epoch"].to_string())
                .map_err(|e| e.to_string())?;
        }
        let response = stub_fetch(&stub, req, &path).await?;
        let text = checked_text(response, &path).await?;
        serde_json::from_str(&text).map_err(|e| ContainerError::from(e.to_string()))
    }

    pub(crate) async fn workspace_blob(
        env: &Env,
        sql: &worker::SqlStorage,
        id: &str,
        key: &str,
        data: Option<Vec<u8>>,
    ) -> Result<Vec<u8>, ContainerError> {
        if key.len() != 64 || !key.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err("invalid hash".into());
        }
        let stub = container_stub(env, id)?;
        let path = format!("/ws/v2/blob/{key}");
        let url = format!("{CONTAINER_BASE_URL}{path}");
        let mut init = RequestInit::new();
        let headers = Headers::new();
        stamp(&headers,sql,id)?;
        headers
            .set("x-nacho-session-id", id)
            .map_err(|e| e.to_string())?;
        init.with_headers(headers);
        if let Some(bytes) = data {
            init.with_method(Method::Put)
                .with_body(Some(js_sys::Uint8Array::from(bytes.as_slice()).into()));
        }
        let req = Request::new_with_init(&url, &init).map_err(|e| e.to_string())?;
        let mut response = stub_fetch(&stub, req, &path).await?;
        check_status(&mut response, &path).await?;
        response
            .bytes()
            .await
            .map_err(|e| ContainerError::from(e.to_string()))
    }

    #[derive(Serialize)]
    struct HelperBody<'a> {
        version: &'a str,
        source: &'a str,
    }

    fn helper_body(access: Option<&WorkspaceGitAccessRes>) -> Option<HelperBody<'_>> {
        let access = access?;
        let version = access.helper_version.trim();
        if version.is_empty() || access.helper_source.is_empty() {
            return None;
        }
        Some(HelperBody {
            version,
            source: access.helper_source.as_str(),
        })
    }

    #[derive(Serialize)]
    struct ContainerExecBody<'a> {
        workspace_epoch: u64,
        session_id: &'a str,
        command: &'a str,
        cwd: &'a str,
        timeout_ms: u64,
        env: &'a BTreeMap<String, String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        helper: Option<HelperBody<'a>>,
    }

    pub struct GitExecContext<'a> {
        pub ctx: &'a Context,
        pub session_id: &'a str,
        pub logical_session_id: Option<&'a str>,
        pub invocation: Option<&'a ToolInvocation>,
        pub handle: Option<&'a str>,
    }

    pub struct ExecContext<'a> {
        pub broker: &'a crate::workspace_broker::Store,
        pub gates: &'a crate::exec_cf::SessionGates,
        pub cwd: &'a str,
        pub env_vars: &'a BTreeMap<String, String>,
        pub git: Option<GitExecContext<'a>>,
    }

    pub async fn is_available(env: &Env, sql:&worker::SqlStorage, session_id: &str) -> bool {
        if !has_container_binding(env) {
            return false;
        }
        status(env,sql, session_id).await.state != ComputeState::IsolateOnly
    }

    pub fn has_container_binding(env: &Env) -> bool {
        env.durable_object(CONTAINER_BINDING).is_ok()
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
        Reflect::apply(&func, target, args).map_err(|e| js_message(&e))
    }

    fn container_stub(env: &Env, session_id: &str) -> Result<Stub, String> {
        let ns = env
            .durable_object(CONTAINER_BINDING)
            .map_err(|e| e.to_string())?;
        let id = ns.id_from_name(session_id).map_err(|e| e.to_string())?;
        id.get_stub().map_err(|e| e.to_string())
    }

    fn stamp(headers:&Headers,sql:&worker::SqlStorage,id:&str)->Result<(),String>{
        let meta=crate::worker_app::turns::session_meta(sql,id).ok_or("Missing container session")?;
        headers.set("x-nacho-zone-id",&meta.zone_id).map_err(|e|e.to_string())
    }

    fn build_request(
        sql:&worker::SqlStorage,
        session_id: &str,
        method: Method,
        path: &str,
        body: Option<String>,
    ) -> Result<Request, String> {
        let url = format!("{CONTAINER_BASE_URL}{path}");
        let headers = Headers::new();
        let _ = headers.set("content-type", "application/json");
        stamp(&headers,sql,session_id)?;
        let _ = headers.set("x-nacho-session-id", session_id);
        let mut init = RequestInit::new();
        init.with_method(method);
        init.with_headers(headers);
        if let Some(body) = body {
            init.with_body(Some(JsValue::from_str(&body)));
        }
        Request::new_with_init(&url, &init).map_err(|e| e.to_string())
    }

    async fn stub_fetch(stub: &Stub, req: Request, path: &str) -> Result<Response, ContainerError> {
        deadline::within(300_000, stub.fetch_with_request(req))
            .await
            .ok_or_else(|| format!("Container request timed out at {path}"))?
            .map_err(|error| {
                non_empty_error(error.to_string(), || format!("Container fetch failed at {path}")).into()
            })
    }

    async fn check_status(resp: &mut Response, path: &str) -> Result<(), ContainerError> {
        let status = resp.status_code();
        if status >= 400 {
            let body = response_text(resp).await.map_err(|error| {
                ContainerError::from(format!("Container HTTP {status} at {path}: {error}"))
            })?;
            return Err(parse_container_error(status, path, &body));
        }
        Ok(())
    }

    async fn checked_text(mut resp: Response, path: &str) -> Result<String, ContainerError> {
        check_status(&mut resp, path).await?;
        response_text(&mut resp).await.map_err(ContainerError::from)
    }

    async fn response_text(resp: &mut Response) -> Result<String, String> {
        deadline::within(deadline::DEFAULT_MS, resp.text())
            .await
            .ok_or_else(|| "Container response timed out".to_owned())?
            .map_err(|e| e.to_string())
    }

    async fn fetch_probe(
        env: &Env,
        sql: &worker::SqlStorage,
        session_id: &str,
        ensure: bool,
    ) -> Result<ContainerProbe, ContainerError> {
        let stub = container_stub(env, session_id)?;
        let (method, path, body, timeout_ms) = if ensure {
            (Method::Post, "/__sandbox/ensure", Some("{}".to_owned()), 60_000)
        } else {
            (Method::Get, "/__sandbox/status", None, 3_500)
        };
        let request = build_request(sql, session_id, method, path, body)?;
        let work = async {
            let response = stub_fetch(&stub, request, path).await?;
            checked_text(response, path).await
        };
        let text = deadline::within(timeout_ms, work)
            .await
            .ok_or_else(|| format!("Container request timed out at {path}"))??;
        Ok(parse_probe_payload(session_id, &text))
    }

    pub async fn status(env: &Env, sql:&worker::SqlStorage, session_id: &str) -> ComputeStatus {
        if container_stub(env, session_id).is_err() {
            return isolate_only_status(session_id);
        }
        match fetch_probe(env, sql, session_id, false).await {
            Ok(probe) => probe.status,
            Err(_) => sleeping_status(session_id, None),
        }
    }

    async fn begin_access(
        git: Option<&GitExecContext<'_>>,
        workspace_session_id: &str,
        boot_id: Option<&str>,
    ) -> Result<Option<(String, WorkspaceGitAccessRes)>, String> {
        let Some(git) = git else {
            return Ok(None);
        };
        let Some(handle) = git
            .handle
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
        else {
            return Ok(None);
        };
        let request = WorkspaceGitAccessReq {
            session_id: workspace_session_id.to_owned(),
            root_session_id: String::new(),
            handle: handle.clone(),
            logical_session_id: git.logical_session_id.map(str::to_owned),
            invocation: git.invocation.cloned(),
            target: SandboxTarget {
                provider_id: "cloudflare".to_owned(),
                provider_service: "service.sandbox.cloudflare".to_owned(),
                instance_id: git.session_id.to_owned(),
                instance_generation: 1,
                boot_id: boot_id.map(str::to_owned),
            },
        };
        let payload = Payload::json(&request).map_err(|error| error.to_string())?;
        let output = match git
            .ctx
            .call_service(services::WORKSPACE_GIT, "begin_git", payload)
            .await
        {
            Ok(output) => output,
            Err(KernelError::ServiceNotFound(_)) => return Ok(None),
            Err(KernelError::Plugin { code, .. })
                if code == "unknown_service" || code == "unknown_method" =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error.to_string()),
        };
        let res: WorkspaceGitAccessRes = output.parse_json().map_err(|error| error.to_string())?;
        Ok(Some((handle, res)))
    }

    async fn finish_access(
        git: Option<&GitExecContext<'_>>,
        handled: Option<(String, WorkspaceGitAccessRes)>,
    ) -> Result<WorkspaceGitAccessRes, String> {
        let Some((handle, _)) = handled else {
            return Ok(WorkspaceGitAccessRes::default());
        };
        let Some(git) = git else {
            return Ok(WorkspaceGitAccessRes::default());
        };
        let request = WorkspaceGitAccessReq {
            handle,
            ..WorkspaceGitAccessReq::default()
        };
        let payload = Payload::json(&request).map_err(|error| error.to_string())?;
        let output = match git
            .ctx
            .call_service(services::WORKSPACE_GIT, "finish_git", payload)
            .await
        {
            Ok(output) => output,
            Err(KernelError::ServiceNotFound(_)) => {
                return Ok(WorkspaceGitAccessRes::default());
            }
            Err(KernelError::Plugin { code, .. })
                if code == "unknown_service" || code == "unknown_method" =>
            {
                return Ok(WorkspaceGitAccessRes::default());
            }
            Err(error) => return Err(error.to_string()),
        };
        output.parse_json().map_err(|error| error.to_string())
    }

    fn isolate_only_status(session_id: &str) -> ComputeStatus {
        ComputeStatus {
            session_id: session_id.to_owned(),
            runtime_id: "cloudflare".to_owned(),
            state: ComputeState::IsolateOnly,
            tier: Some("isolate".to_owned()),
            instance_size: None,
            detail: Some("Zero-container isolate (container binding not enabled)".to_owned()),
            can_sleep: false,
        }
    }

    pub async fn sleep(env: &Env, sql:&worker::SqlStorage, session_id: &str) -> Result<ComputeStatus, String> {
        let stub = container_stub(env, session_id)?;
        let req = build_request(sql,
            session_id,
            Method::Post,
            "/__sandbox/sleep",
            Some("{}".to_owned()),
        )?;
        if stub_fetch(&stub, req, "/__sandbox/sleep").await?.status_code() >= 400 {
            return Err("Workspace handoff failed".into());
        }
        Ok(status(env,sql, session_id).await)
    }

    pub async fn import_file(env: &Env, sql:&worker::SqlStorage, session_id: &str, body: Value) -> Result<(), String> {
        let stub = container_stub(env, session_id)?;
        let request = build_request(sql,
            session_id,
            Method::Post,
            "/__sandbox/import-file",
            Some(body.to_string()),
        )?;
        match stub_fetch(&stub, request, "/__sandbox/import-file").await?.status_code() {
            200 => Ok(()),
            409 => Err("Destination exists or is not a safe workspace path".into()),
            _ => Err("Could not import file into the Linux sandbox".into()),
        }
    }

    pub async fn snapshot_output(
        env: &Env, sql:&worker::SqlStorage,
        session_id: &str,
        path: &str,
        key: &str,
    ) -> Result<(), String> {
        let stub = container_stub(env, session_id)?;
        let body = serde_json::json!({"key":key, "path":path}).to_string();
        let request = build_request(sql,
            session_id,
            Method::Post,
            "/__sandbox/attachment",
            Some(body),
        )?;
        let response = stub_fetch(&stub, request, "/__sandbox/attachment").await?;
        match response.status_code() {
            200 => Ok(()),
            413 => Err("Expected a regular file up to 512 MiB".into()),
            _ => Err("Container file unavailable; check the path and active workspace".into()),
        }
    }

    pub async fn read_bytes(
        env: &Env, sql:&worker::SqlStorage,
        req: &nacho_contracts::workspace::ReadFileReq,
    ) -> Result<Value, String> {
        if status(env,sql, &req.session_id).await.state != ComputeState::Awake {
            return Err("Workspace is not awake; generate the file again before attaching".into());
        }
        let stub = container_stub(env, &req.session_id)?;
        let body = serde_json::to_string(req).map_err(|e| e.to_string())?;
        let request = build_request(sql,
            &req.session_id,
            Method::Post,
            "/read-bytes",
            Some(body),
        )?;
        let mut response = stub_fetch(&stub, request, "/read-bytes").await?;
        match response.status_code() {
            200 => response.json().await.map_err(|e| e.to_string()),
            413 => Err("Expected a regular file up to 4 MiB".into()),
            _ => Err("Container file unavailable".into()),
        }
    }

    async fn select_probe(
        env: &Env, sql:&worker::SqlStorage,
        req: &ExecRequest,
        git: Option<&GitExecContext<'_>>,
    ) -> Result<ContainerProbe, ContainerError> {
        let ensure = git.is_some_and(|item| item.handle.is_some());
        fetch_probe(env, sql, &req.session_id, ensure).await
    }

    struct StreamTarget<'a> {
        call_id: Option<&'a str>,
        hub: &'a StreamHub,
        session_id: &'a str,
    }

    struct ExecBootstrap<'a> {
        epoch: u64,
        access: Option<&'a WorkspaceGitAccessRes>,
    }

    async fn execute_request(
        env: &Env,
        req: &ExecRequest,
        ctx: &ExecContext<'_>,
        target: &StreamTarget<'_>,
        bootstrap: &ExecBootstrap<'_>,
    ) -> Result<ExecResult, String> {
        let stub = container_stub(env, &req.session_id)?;
        let exec_env = merge_git_env(ctx.env_vars, bootstrap.access);
        let body = ContainerExecBody {
            workspace_epoch: bootstrap.epoch,
            session_id: &req.session_id,
            command: &req.code,
            cwd: ctx.cwd,
            timeout_ms: req.timeout_ms,
            env: &exec_env,
            helper: helper_body(bootstrap.access),
        };
        let payload = serde_json::to_string(&body).map_err(|e| e.to_string())?;
        let http_req = build_request(&ctx.broker.sql(),
            &req.session_id,
            Method::Post,
            "/exec/stream",
            Some(payload),
        )?;
        let logical=crate::worker_app::turns::session_meta(&ctx.broker.sql(),target.session_id).ok_or("Missing session")?;
        if http_req.headers().get("x-nacho-zone-id").map_err(|e|e.to_string())?.as_deref()!=Some(logical.zone_id.as_str()){return Err("zone identity mismatch".into())}
        let work = async {
            let mut resp = stub
                .fetch_with_request(http_req)
                .await
                .map_err(|e| e.to_string())?;
            check_status(&mut resp, "/exec/stream")
                .await
                .map_err(String::from)?;
            stream_sse_response(target, &mut resp).await
        };
        deadline::within(deadline::exec_ms(req.timeout_ms), work)
            .await
            .ok_or_else(|| "Container execution timed out".to_owned())?
    }

    pub async fn exec_streaming(
        env: &Env,
        hub: &StreamHub,
        req: &ExecRequest,
        ctx: &ExecContext<'_>,
        event_session_id: &str,
    ) -> Result<ExecResult, ContainerError> {
        let git = ctx.git.as_ref();
        let _command = ctx.gates.execution(&req.session_id).await;
        let probe = select_probe(env,&ctx.broker.sql(), req, git).await?;
        let attach_ctx = crate::workspace_broker::ContainerAttachCtx {
            ctx: git.map(|g| g.ctx),
            hydration: req.hydration.as_ref(),
            logical_id: event_session_id,
            boot_id: probe.boot_id.as_deref(),
        };
        let _gate = ctx.gates.lock(&req.session_id).await;
        let epoch = crate::workspace_broker::attach_container(
            ctx.broker,
            env,
            &req.session_id,
            &attach_ctx,
        )
        .await?;
        drop(_gate);
        let handoff = begin_access(git, &req.session_id, probe.boot_id.as_deref()).await?;
        let access = handoff.as_ref().map(|(_, res)| res);
        let target = StreamTarget {
            hub,
            session_id: event_session_id,
            call_id: req.invocation.as_ref().and_then(|i| i.call_id.as_deref()),
        };
        let bootstrap = ExecBootstrap { access, epoch };
        let work = execute_request(env, req, ctx, &target, &bootstrap).await;
        let finish = finish_access(git, handoff).await;
        match (work, finish) {
            (Ok(mut result), Ok(finished)) => {
                let _gate = ctx.gates.lock(&req.session_id).await;
                crate::workspace_broker::commit_container(
                    ctx.broker,
                    env,
                    &req.session_id,
                    epoch,
                    &mut result,
                )
                .await?;
                result.pending = finished.pending;
                Ok(result)
            }
            (Err(error), _) | (Ok(_), Err(error)) => Err(error.into()),
        }
    }

    async fn stream_sse_response(
        target: &StreamTarget<'_>,
        resp: &mut Response,
    ) -> Result<ExecResult, String> {
        let Ok(mut stream) = resp.stream() else {
            let raw = response_text(resp).await?;
            return parse_fallback_response(target, &raw);
        };
        let mut raw_body = String::new();
        let mut line_buf = String::new();
        let mut final_result: Option<ExecResult> = None;
        while let Some(chunk) = stream.next().await {
            let bytes = chunk.map_err(|e| e.to_string())?;
            let text = String::from_utf8_lossy(&bytes);
            raw_body.push_str(&text);
            line_buf.push_str(&text);
            while let Some(pos) = line_buf.find('\n') {
                let line = line_buf[..pos].trim_end_matches('\r').to_owned();
                line_buf.drain(..=pos);
                if let Some(done) = handle_sse_line(target, &line) {
                    final_result = Some(done);
                }
            }
        }
        if !line_buf.trim().is_empty()
            && let Some(done) = handle_sse_line(target, line_buf.trim())
        {
            final_result = Some(done);
        }
        if let Some(res) = final_result {
            return Ok(res);
        }
        if raw_body.trim().is_empty() {
            return Err("container command stream closed before completion".to_owned());
        }
        let mut parsed: ExecResult = serde_json::from_str(&raw_body)
            .map_err(|_| "container command stream interrupted before completion".to_owned())?;
        parsed.backend_used = CONTAINER_BACKEND.to_owned();
        parsed.pending = None;
        Ok(parsed)
    }

    fn parse_fallback_response(target: &StreamTarget<'_>, raw: &str) -> Result<ExecResult, String> {
        let mut final_result = None;
        for line in raw.lines() {
            if let Some(done) = handle_sse_line(target, line) {
                final_result = Some(done);
            }
        }
        if let Some(res) = final_result {
            return Ok(res);
        }
        let mut parsed: ExecResult = serde_json::from_str(raw).map_err(|e| e.to_string())?;
        parsed.backend_used = CONTAINER_BACKEND.to_owned();
        parsed.pending = None;
        Ok(parsed)
    }

    fn handle_sse_line(target: &StreamTarget<'_>, line: &str) -> Option<ExecResult> {
        let data = line.trim().strip_prefix("data:")?;
        let value: Value = serde_json::from_str(data.trim()).ok()?;
        match value.get("type").and_then(Value::as_str) {
            Some("chunk") => {
                if let Some(chunk) = value.get("chunk").and_then(Value::as_str) {
                    target.hub.broadcast_exec(
                        target.session_id,
                        ExecChunk {
                            call_id: target.call_id,
                            stream: value["stream"].as_str().unwrap_or("stdout"),
                            chunk,
                            backend: Some(CONTAINER_BACKEND),
                        },
                    );
                }
                None
            }
            Some("done") => {
                let res_val = value.get("result")?;
                let mut parsed: ExecResult = serde_json::from_value(res_val.clone()).ok()?;
                parsed.backend_used = CONTAINER_BACKEND.to_owned();
                parsed.pending = None;
                Some(parsed)
            }
            _ => None,
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub use wasm::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structured_startup_errors_preserve_code_and_message() {
        for code in [
            "sandbox_quota_exhausted",
            "sandbox_start_failed",
            "sandbox_rate_limited",
        ] {
            let body = serde_json::json!({"code": code, "error": "no container instance"});
            let error = parse_container_error(503, "/__sandbox/ensure", &body.to_string());
            assert_eq!(error.code, code);
            assert_eq!(error.message, "no container instance");
            let after_dispatch = ContainerError::from(String::from(error));
            assert_eq!(after_dispatch.code, "cf_container");
        }
    }

    #[test]
    fn empty_http_errors_include_status_and_path() {
        for body in ["", "  ", r#"{"error":""}"#] {
            let error = parse_container_error(500, "/ws/v2/info", body);
            assert_eq!(error.code, "cf_container");
            assert!(error.message.contains("500"));
            assert!(error.message.contains("/ws/v2/info"));
        }
    }

    #[test]
    fn empty_raw_errors_use_non_empty_fallback() {
        assert_eq!(
            non_empty_error(String::new(), || "fetch failed".into()),
            "fetch failed"
        );
        assert!(!non_empty_error(" ".into(), String::new).is_empty());
        assert!(!ContainerError::from("").message.is_empty());
    }
}
