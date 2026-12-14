use std::future::Future;

use nacho_contracts::runtime::{ComputeState, ComputeStatus};
use serde::Deserialize;

pub(crate) const STATUS_PROBE_TIMEOUT_MS: u64 = 3_500;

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

fn timed_out_status(session_id: &str) -> ComputeStatus {
    ComputeStatus {
        session_id: session_id.to_owned(),
        runtime_id: "cloudflare".to_owned(),
        state: ComputeState::Sleeping,
        tier: Some("isolate".to_owned()),
        instance_size: None,
        detail: Some("Container status timed out (sleeping or waking)".to_owned()),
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

fn status_from_probe(session_id: &str, outcome: Option<Result<String, String>>) -> ComputeStatus {
    match outcome {
        Some(Ok(text)) => parse_status_payload(session_id, &text),
        Some(Err(_)) => sleeping_status(session_id, None),
        None => timed_out_status(session_id),
    }
}

async fn probe_status_with<W, WFut, P, PFut>(
    session_id: &str,
    within: W,
    probe: P,
) -> ComputeStatus
where
    W: FnOnce(u64, PFut) -> WFut,
    WFut: Future<Output = Option<Result<String, String>>>,
    P: FnOnce() -> PFut,
    PFut: Future<Output = Result<String, String>>,
{
    let outcome = within(STATUS_PROBE_TIMEOUT_MS, probe()).await;
    status_from_probe(session_id, outcome)
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use std::collections::BTreeMap;

    use futures_util::StreamExt;
    use js_sys::{Array, Function, Promise, Reflect};
    use nacho_contracts::exec::{ExecRequest, ExecResult};
    use nacho_contracts::runtime::{ComputeState, ComputeStatus};
    use serde::Serialize;
    use serde_json::{Value, json};
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::JsFuture;
    use worker::{Env, Headers, Method, Request, RequestInit, Response, Stub};

    use super::{probe_status_with, sleeping_status};
    use crate::deadline;
    use crate::stream_cf::StreamHub;

    pub const CONTAINER_BINDING: &str = "SANDBOX_CONTAINER";
    pub const CONTAINER_BACKEND: &str = "cf-container";

    const CONTAINER_BASE_URL: &str = "https://sandbox.internal";
    const CHANGES_TIMEOUT_MS: u64 = 10_000;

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
    }

    #[derive(Serialize)]
    struct SyncBody<'a> {
        files: &'a BTreeMap<String, String>,
        deleted_files: &'a [String],
    }

    #[derive(Serialize)]
    struct ContainerExecBody<'a> {
        session_id: &'a str,
        command: &'a str,
        cwd: &'a str,
        timeout_ms: u64,
        env: &'a BTreeMap<String, String>,
    }

    pub struct ExecContext<'a> {
        pub cwd: &'a str,
        pub env_vars: &'a BTreeMap<String, String>,
        pub pending_deletes: &'a [String],
        pub synced_hashes: &'a BTreeMap<String, u64>,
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
        func.apply(target, args).map_err(|e| js_message(&e))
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

    pub async fn status(env: &Env, session_id: &str) -> ComputeStatus {
        let Ok(stub) = container_stub(env, session_id) else {
            return isolate_only_status(session_id);
        };
        let Ok(req) = build_request(session_id, Method::Get, "/__sandbox/status", None) else {
            return sleeping_status(session_id, None);
        };
        probe_status_with(session_id, deadline::within, || async move {
                let mut resp = stub
                    .fetch_with_request(req)
                    .await
                    .map_err(|e| e.to_string())?;
                resp.text().await.map_err(|e| e.to_string())
            },
        )
        .await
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
    ) -> Result<(), String> {
        let stub = container_stub(env, &req.session_id)?;
        let current = status(env, &req.session_id).await;
        let already_hydrated = current.state == ComputeState::Awake
            && current
                .detail
                .as_deref()
                .is_some_and(|d| d.contains("hydrated") || d.contains("Hydrated"));
        if !already_hydrated {
            return post_full_hydrate(&stub, req, ctx.pending_deletes).await;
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
    ) -> Result<(), String> {
        let mut merged = req.workspace_files.clone();
        if let Some(h) = req.hydration.as_ref() {
            for (k, v) in &h.untracked_files {
                merged.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
        let body = HydrateBody {
            session_id: &req.session_id,
            remote_url: req.hydration.as_ref().and_then(|h| h.remote_url.as_deref()),
            branch: req.hydration.as_ref().and_then(|h| h.branch.as_deref()),
            commit: req.hydration.as_ref().and_then(|h| h.commit.as_deref()),
            bundle_base64: req
                .hydration
                .as_ref()
                .and_then(|h| h.bundle_base64.as_deref()),
            patch: req.hydration.as_ref().and_then(|h| h.patch.as_deref()),
            files: &merged,
            deleted_files,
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

    pub async fn exec_streaming(
        env: &Env,
        hub: &StreamHub,
        req: &ExecRequest,
        ctx: &ExecContext<'_>,
    ) -> Result<ExecResult, String> {
        ensure_hydrated(env, req, ctx).await?;
        let stub = container_stub(env, &req.session_id)?;
        let body = ContainerExecBody {
            session_id: &req.session_id,
            command: &req.code,
            cwd: ctx.cwd,
            timeout_ms: req.timeout_ms,
            env: ctx.env_vars,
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
            stream_sse_response(&req.session_id, &mut resp, hub).await
        };
        deadline::within(deadline::exec_ms(req.timeout_ms), work)
            .await
            .ok_or_else(|| "Container execution timed out".to_owned())?
    }

    async fn stream_sse_response(
        session_id: &str,
        resp: &mut Response,
        hub: &StreamHub,
    ) -> Result<ExecResult, String> {
        let Ok(mut stream) = resp.stream() else {
            let raw = response_text(resp).await?;
            return parse_fallback_response(session_id, &raw, hub);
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
                if let Some(done) = handle_sse_line(session_id, &line, hub) {
                    final_result = Some(done);
                }
            }
        }
        if !line_buf.trim().is_empty()
            && let Some(done) = handle_sse_line(session_id, line_buf.trim(), hub)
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
        Ok(parsed)
    }

    fn parse_fallback_response(
        session_id: &str,
        raw: &str,
        hub: &StreamHub,
    ) -> Result<ExecResult, String> {
        let mut final_result = None;
        for line in raw.lines() {
            if let Some(done) = handle_sse_line(session_id, line, hub) {
                final_result = Some(done);
            }
        }
        if let Some(res) = final_result {
            return Ok(res);
        }
        let mut parsed: ExecResult = serde_json::from_str(raw).map_err(|e| e.to_string())?;
        parsed.backend_used = CONTAINER_BACKEND.to_owned();
        Ok(parsed)
    }

    fn handle_sse_line(session_id: &str, line: &str, hub: &StreamHub) -> Option<ExecResult> {
        let data = line.trim().strip_prefix("data:")?;
        let value: Value = serde_json::from_str(data.trim()).ok()?;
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
                None
            }
            Some("done") => {
                let res_val = value.get("result")?;
                let mut parsed: ExecResult = serde_json::from_value(res_val.clone()).ok()?;
                parsed.backend_used = CONTAINER_BACKEND.to_owned();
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
    use std::cell::Cell;
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    use super::*;

    fn block_on<F: Future>(fut: F) -> F::Output {
        let mut fut = pin!(fut);
        let mut cx = Context::from_waker(Waker::noop());
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(out) => out,
            Poll::Pending => panic!("unexpected pending future in container_cf test"),
        }
    }

    #[test]
    fn status_probe_timeout_is_bounded_at_3500ms_and_maps_to_sleeping() {
        let seen_timeout = Cell::new(0_u64);
        let status = block_on(probe_status_with(
            "sess-timeout",
            |timeout_ms, _fut| {
                seen_timeout.set(timeout_ms);
                async { None }
            },
            || async { Ok(r#"{"state":"awake"}"#.to_owned()) },
        ));
        assert_eq!(seen_timeout.get(), 3_500);
        assert_eq!(STATUS_PROBE_TIMEOUT_MS, 3_500);
        assert_eq!(status.session_id, "sess-timeout");
        assert_eq!(status.state, ComputeState::Sleeping);
        assert!(!status.can_sleep);
        assert!(status.can_pull_changes);
        assert!(
            status
                .detail
                .as_deref()
                .is_some_and(|d| d.contains("timed out"))
        );
    }

    #[test]
    fn status_probe_maps_awake_waking_isolate_and_errors_cleanly() {
        let awake = block_on(probe_status_with(
            "s-awake",
            |_ms, fut| async move { Some(fut.await) },
            || async { Ok(r#"{"state":"awake","hydrated":true,"instance_size":"2 vCPU"}"#.into()) },
        ));
        assert_eq!(awake.state, ComputeState::Awake);
        assert!(awake.can_sleep);
        assert_eq!(awake.tier.as_deref(), Some("container"));
        assert_eq!(awake.instance_size.as_deref(), Some("2 vCPU"));
        assert_eq!(awake.detail.as_deref(), Some("Workspace hydrated"));

        let waking = status_from_probe("s-wake", Some(Ok(r#"{"state":"waking"}"#.into())));
        assert_eq!(waking.state, ComputeState::Waking);
        assert!(waking.can_sleep);
        assert_eq!(waking.tier.as_deref(), Some("container"));

        let isolate = status_from_probe("s-iso", Some(Ok(r#"{"state":"isolate_only"}"#.into())));
        assert_eq!(isolate.state, ComputeState::IsolateOnly);
        assert!(!isolate.can_sleep);

        let errored = status_from_probe("s-err", Some(Err("connection reset".into())));
        assert_eq!(errored.state, ComputeState::Sleeping);
        assert!(!errored.can_sleep);
        assert!(errored.can_pull_changes);
    }
}
