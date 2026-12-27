use std::collections::BTreeMap;

use nacho_contracts::runtime::{ComputeState, ComputeStatus};
use nacho_contracts::workspace_git::WorkspaceGitAccessRes;
use serde::Deserialize;

#[derive(Deserialize, Default)]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
struct SandboxStatusPayload {
    #[serde(default)]
    state: String,
    #[serde(default)]
    instance_size: Option<String>,
    #[serde(default)]
    hydrated: bool,
    #[serde(default)]
    boot_id: Option<String>,
    #[serde(default)]
    detail: Option<String>,
}

#[derive(Debug, Clone)]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) struct ContainerProbe {
    pub status: ComputeStatus,
    pub hydrated: bool,
    pub boot_id: Option<String>,
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn parse_probe_payload(session_id: &str, text: &str) -> ContainerProbe {
    let parsed: SandboxStatusPayload = serde_json::from_str(text).unwrap_or_default();
    let status = parse_status_payload(session_id, text);
    ContainerProbe {
        status,
        hydrated: parsed.hydrated,
        boot_id: parsed.boot_id.filter(|value| !value.trim().is_empty()),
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

    use super::{ContainerProbe, merge_git_env, parse_probe_payload, sleeping_status};
    use crate::deadline;
    use crate::stream_cf::{ExecChunk, StreamHub};

    pub const CONTAINER_BINDING: &str = "SANDBOX_CONTAINER";
    pub const CONTAINER_BACKEND: &str = "cf-container";

    const CONTAINER_BASE_URL: &str = "https://sandbox.internal";
    const CHANGES_TIMEOUT_MS: u64 = 10_000;
    async fn prepare_owner(
        env: &Env,
        id: &str,
        db: &crate::workspace_broker::Store,
    ) -> Result<Option<u64>, String> {
        let stub = container_stub(env, id)?;
        let mut response =
            stub_fetch(&stub, build_request(id, Method::Get, "/health", None)?).await?;
        let health: Value = serde_json::from_str(&response_text(&mut response).await?)
            .map_err(|e| e.to_string())?;
        if response.status_code() >= 400 {
            return Err("container health unavailable".into());
        }
        if !health["capabilities"]
            .as_array()
            .is_some_and(|caps| caps.iter().any(|v| v == "workspace_v2"))
        {
            crate::workspace_broker::can_reclaim_isolate(db, id)?;
            crate::workspace_broker::reclaim_isolate(db, id)?;
            return Ok(None);
        }
        crate::workspace_broker::attach_container(db, env, id, health["hydrated"] == true)
            .await
            .map(Some)
    }

    pub(crate) async fn workspace_call<T: serde::de::DeserializeOwned>(
        env: &Env,
        id: &str,
        method: &str,
        body: Value,
    ) -> Result<T, String> {
        let stub = container_stub(env, id)?;
        let req = build_request(
            id,
            Method::Post,
            &format!("/ws/v2/{method}"),
            Some(body.to_string()),
        )?;
        let mut response = stub_fetch(&stub, req).await?;
        let text = response_text(&mut response).await?;
        if response.status_code() >= 400 {
            return Err(text);
        }
        serde_json::from_str(&text).map_err(|e| e.to_string())
    }

    pub(crate) async fn workspace_blob(
        env: &Env,
        id: &str,
        key: &str,
        data: Option<Vec<u8>>,
    ) -> Result<Vec<u8>, String> {
        if key.len() != 64 || !key.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err("invalid hash".into());
        }
        let stub = container_stub(env, id)?;
        let url = format!("{CONTAINER_BASE_URL}/ws/v2/blob/{key}");
        let mut init = RequestInit::new();
        let headers = Headers::new();
        headers
            .set("x-nacho-session-id", id)
            .map_err(|e| e.to_string())?;
        init.with_headers(headers);
        if let Some(bytes) = data {
            init.with_method(Method::Put)
                .with_body(Some(js_sys::Uint8Array::from(bytes.as_slice()).into()));
        }
        let req = Request::new_with_init(&url, &init).map_err(|e| e.to_string())?;
        let mut response = stub_fetch(&stub, req).await?;
        if response.status_code() >= 400 {
            return Err("blob transfer failed".into());
        }
        response.bytes().await.map_err(|e| e.to_string())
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
        deleted_files: &'a [String],
        env: &'a BTreeMap<String, String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        helper: Option<HelperBody<'a>>,
    }

    #[derive(Serialize)]
    struct SyncBody<'a> {
        files: &'a BTreeMap<String, String>,
        deleted_files: &'a [String],
        env: &'a BTreeMap<String, String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        helper: Option<HelperBody<'a>>,
    }

    #[derive(Serialize)]
    struct ContainerExecBody<'a> {
        workspace_epoch: Option<u64>,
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
        pub cwd: &'a str,
        pub env_vars: &'a BTreeMap<String, String>,
        pub pending_deletes: &'a [String],
        pub synced_hashes: &'a BTreeMap<String, u64>,
        pub git: Option<GitExecContext<'a>>,
    }

    pub fn content_hash(text: &str) -> u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in text.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        hash
    }

    pub async fn is_available(env: &Env, session_id: &str) -> bool {
        if !has_container_binding(env) {
            return false;
        }
        status(env, session_id).await.state != ComputeState::IsolateOnly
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

    fn build_request(
        session_id: &str,
        method: Method,
        path: &str,
        body: Option<String>,
    ) -> Result<Request, String> {
        let url = format!("{CONTAINER_BASE_URL}{path}");
        let headers = Headers::new();
        let _ = headers.set("content-type", "application/json");
        let _ = headers.set("x-nacho-session-id", session_id);
        let mut init = RequestInit::new();
        init.with_method(method);
        init.with_headers(headers);
        if let Some(body) = body {
            init.with_body(Some(JsValue::from_str(&body)));
        }
        Request::new_with_init(&url, &init).map_err(|e| e.to_string())
    }

    async fn stub_fetch(stub: &Stub, req: Request) -> Result<Response, String> {
        deadline::within(300_000, stub.fetch_with_request(req))
            .await
            .ok_or_else(|| "Container request timed out".to_owned())?
            .map_err(|e| e.to_string())
    }

    async fn response_text(resp: &mut Response) -> Result<String, String> {
        deadline::within(deadline::DEFAULT_MS, resp.text())
            .await
            .ok_or_else(|| "Container response timed out".to_owned())?
            .map_err(|e| e.to_string())
    }

    async fn fetch_probe(
        env: &Env,
        session_id: &str,
        ensure: bool,
        timeout_ms: u64,
    ) -> Option<ContainerProbe> {
        let stub = container_stub(env, session_id).ok()?;
        let request = if ensure {
            build_request(session_id, Method::Post, "/__sandbox/ensure", Some("{}".to_owned()))
        } else {
            build_request(session_id, Method::Get, "/__sandbox/status", None)
        }
        .ok()?;
        let text = deadline::within(timeout_ms, async move {
            let mut resp = stub
                .fetch_with_request(request)
                .await
                .map_err(|e| e.to_string())?;
            resp.text().await.map_err(|e| e.to_string())
        })
        .await?
        .ok()?;
        Some(parse_probe_payload(session_id, &text))
    }

    pub async fn probe(env: &Env, session_id: &str) -> Option<ContainerProbe> {
        fetch_probe(env, session_id, false, 3_500).await
    }

    pub async fn status(env: &Env, session_id: &str) -> ComputeStatus {
        if container_stub(env, session_id).is_err() {
            return isolate_only_status(session_id);
        }
        match probe(env, session_id).await {
            Some(probe) => probe.status,
            None => sleeping_status(session_id, None),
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
        let res: WorkspaceGitAccessRes =
            output.parse_json().map_err(|error| error.to_string())?;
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
            can_pull_changes: true,
        }
    }

    pub async fn sleep(env: &Env, session_id: &str) -> Result<ComputeStatus, String> {
        let stub = container_stub(env, session_id)?;
        let req = build_request(
            session_id,
            Method::Post,
            "/__sandbox/sleep",
            Some("{}".to_owned()),
        )?;
        let _ = stub_fetch(&stub, req).await?;
        Ok(status(env, session_id).await)
    }

    pub async fn import_file(env: &Env, session_id: &str, body: Value) -> Result<(), String> {
        let stub = container_stub(env, session_id)?;
        let request = build_request(session_id, Method::Post, "/__sandbox/import-file", Some(body.to_string()))?;
        match stub_fetch(&stub, request).await?.status_code() {
            200 => Ok(()),
            409 => Err("Destination exists or is not a safe workspace path".into()),
            _ => Err("Could not import file into the Linux sandbox".into()),
        }
    }

    pub async fn snapshot_output(env: &Env, session_id: &str, path: &str, key: &str) -> Result<(), String> {
        let stub = container_stub(env, session_id)?;
        let body = serde_json::json!({"key":key, "path":path}).to_string();
        let request = build_request(session_id, Method::Post, "/__sandbox/attachment", Some(body))?;
        let response = stub_fetch(&stub, request).await?;
        match response.status_code() {
            200 => Ok(()),
            413 => Err("Expected a regular file up to 512 MiB".into()),
            _ => Err("Container file unavailable; check the path and active workspace".into()),
        }
    }

    pub async fn read_bytes(env: &Env, req: &nacho_contracts::workspace::ReadFileReq) -> Result<Value, String> {
        if status(env, &req.session_id).await.state != ComputeState::Awake {
            return Err("Workspace is not awake; generate the file again before attaching".into());
        }
        let stub = container_stub(env, &req.session_id)?;
        let body = serde_json::to_string(req).map_err(|e| e.to_string())?;
        let request = build_request(&req.session_id, Method::Post, "/read-bytes", Some(body))?;
        let mut response = stub_fetch(&stub, request).await?;
        match response.status_code() {
            200 => response.json().await.map_err(|e| e.to_string()),
            413 => Err("Expected a regular file up to 4 MiB".into()),
            _ => Err("Container file unavailable".into()),
        }
    }

    pub async fn fetch_changes(env: &Env, session_id: &str) -> Result<Option<Value>, String> {
        let current = status(env, session_id).await;
        if current.state != ComputeState::Awake {
            return Ok(None);
        }
        let stub = container_stub(env, session_id)?;
        let req = build_request(session_id, Method::Get, "/changes", None)?;
        let text = deadline::within(CHANGES_TIMEOUT_MS, async {
            let mut resp = stub
                .fetch_with_request(req)
                .await
                .map_err(|e| e.to_string())?;
            resp.text().await.map_err(|e| e.to_string())
        })
        .await
        .ok_or_else(|| "Container changes request timed out".to_owned())??;
        let val: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        Ok(Some(val))
    }

    async fn ensure_hydrated(
        env: &Env,
        req: &ExecRequest,
        ctx: &ExecContext<'_>,
        probe: &ContainerProbe,
        access: Option<&WorkspaceGitAccessRes>,
    ) -> Result<(), String> {
        let stub = container_stub(env, &req.session_id)?;
        let access_env = merge_git_env(ctx.env_vars, access);
        let helper = helper_body(access);
        if probe.status.state != ComputeState::Awake || !probe.hydrated {
            return post_full_hydrate(
                &stub,
                req,
                ctx.pending_deletes,
                &access_env,
                helper,
            )
            .await;
        }
        let delta: BTreeMap<String, String> = req
            .workspace_files
            .iter()
            .filter(|(k, v)| ctx.synced_hashes.get(*k) != Some(&content_hash(v)))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if delta.is_empty() && ctx.pending_deletes.is_empty() {
            return Ok(());
        }
        let sync = SyncBody {
            files: &delta,
            deleted_files: ctx.pending_deletes,
            env: &access_env,
            helper,
        };
        let payload = serde_json::to_string(&sync).map_err(|e| e.to_string())?;
        let http_req = build_request(&req.session_id, Method::Post, "/sync", Some(payload))?;
        let mut resp = stub_fetch(&stub, http_req).await?;
        if resp.status_code() >= 400 {
            let text = response_text(&mut resp).await?;
            return Err(format!(
                "container sync failed ({}): {text}",
                resp.status_code()
            ));
        }
        Ok(())
    }

    async fn post_full_hydrate(
        stub: &Stub,
        req: &ExecRequest,
        deleted_files: &[String],
        env: &BTreeMap<String, String>,
        helper: Option<HelperBody<'_>>,
    ) -> Result<(), String> {
        let mut merged = req.workspace_files.clone();
        if let Some(h) = req.hydration.as_ref() {
            for (k, v) in &h.untracked_files {
                merged.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
        let remote_override = env
            .get("NACHO_GIT_REMOTE_URL")
            .map(String::as_str)
            .filter(|value| !value.trim().is_empty());
        let body = HydrateBody {
            session_id: &req.session_id,
            remote_url: remote_override.or(req.hydration.as_ref().and_then(|h| h.remote_url.as_deref())),
            branch: req.hydration.as_ref().and_then(|h| h.branch.as_deref()),
            commit: req.hydration.as_ref().and_then(|h| h.commit.as_deref()),
            bundle_base64: req
                .hydration
                .as_ref()
                .and_then(|h| h.bundle_base64.as_deref()),
            patch: req.hydration.as_ref().and_then(|h| h.patch.as_deref()),
            files: &merged,
            deleted_files,
            env,
            helper,
        };
        let payload = serde_json::to_string(&body).map_err(|e| e.to_string())?;
        let http_req = build_request(&req.session_id, Method::Post, "/hydrate", Some(payload))?;
        let mut resp = stub_fetch(stub, http_req).await?;
        if resp.status_code() >= 400 {
            let text = response_text(&mut resp).await?;
            return Err(format!(
                "container hydrate failed ({}): {text}",
                resp.status_code()
            ));
        }
        Ok(())
    }

    async fn select_probe(
        env: &Env,
        req: &ExecRequest,
        git: Option<&GitExecContext<'_>>,
    ) -> Result<ContainerProbe, String> {
        if git.is_some_and(|item| item.handle.is_some()) {
            fetch_probe(env, &req.session_id, true, 60_000)
                .await
                .ok_or_else(|| "Container ensure request timed out".to_owned())
        } else {
            probe(env, &req.session_id)
                .await
                .ok_or_else(|| "Container status probe timed out".to_owned())
        }
    }

    struct StreamTarget<'a> {
        call_id: Option<&'a str>,
        hub: &'a StreamHub,
        session_id: &'a str,
    }

    struct ExecBootstrap<'a> {
        epoch: Option<u64>,
        probe: &'a ContainerProbe,
        access: Option<&'a WorkspaceGitAccessRes>,
    }

    async fn execute_request(
        env: &Env,
        req: &ExecRequest,
        ctx: &ExecContext<'_>,
        target: &StreamTarget<'_>,
        bootstrap: &ExecBootstrap<'_>,
    ) -> Result<ExecResult, String> {
        if bootstrap.epoch.is_none() {
            let mut legacy = req.clone();
            if legacy.workspace_deferred {
                legacy.workspace_files =
                    crate::workspace_broker::legacy_files(ctx.broker, &req.session_id)?;
            }
            ensure_hydrated(env, &legacy, ctx, bootstrap.probe, bootstrap.access).await?;
        }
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
        let http_req =
            build_request(&req.session_id, Method::Post, "/exec/stream", Some(payload))?;
        let work = async {
            let mut resp = stub
                .fetch_with_request(http_req)
                .await
                .map_err(|e| e.to_string())?;
            if resp.status_code() >= 400 {
                let text = response_text(&mut resp).await?;
                return Err(format!(
                    "container exec failed ({}): {text}",
                    resp.status_code()
                ));
            }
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
    ) -> Result<ExecResult, String> {
        let git = ctx.git.as_ref();
        let probe = select_probe(env, req, git).await?;
        let epoch = prepare_owner(env, &req.session_id, ctx.broker).await?;
        let handoff = begin_access(git, &req.session_id, probe.boot_id.as_deref()).await?;
        let access = handoff.as_ref().map(|(_, res)| res);
        let target = StreamTarget {
            hub,
            session_id: event_session_id,
            call_id: req.invocation.as_ref().and_then(|i| i.call_id.as_deref()),
        };
        let bootstrap = ExecBootstrap {
            probe: &probe,
            access,
            epoch,
        };
        let work = execute_request(env, req, ctx, &target, &bootstrap).await;
        let finish = finish_access(git, handoff).await;
        match (work, finish) {
            (Ok(mut result), Ok(finished)) => {
                if let Some(epoch) = epoch {
                    result.workspace_epoch = Some(epoch);
                    if let Err(e) = crate::workspace_broker::commit_container(
                        ctx.broker,
                        env,
                        &req.session_id,
                        epoch,
                        &mut result,
                    )
                    .await
                    {
                        if !result.workspace_committed
                            || crate::workspace_broker::is_fencing_error(&e)
                        {
                            return Err(e);
                        }
                        worker::console_warn!("workspace catch-up pending: {}", e);
                    }
                }
                result.pending = finished.pending;
                Ok(result)
            }
            (Err(error), _) => Err(error),
            (Ok(_), Err(error)) => Err(error),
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
