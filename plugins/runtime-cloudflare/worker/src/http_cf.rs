use std::collections::BTreeMap;
use std::future::Future;
use std::sync::{Arc, Mutex};

use crate::alarm::Owner;
use crate::deadline;

use futures_util::StreamExt;
use nacho_contracts::storage::KvPutReq;
use nacho_contracts::{http, services, topics};
use nacho_kernel::{BoxFuture, Caller, Context, KernelError, Manifest, Payload, PluginInstance};
use serde_json::{Value, json};
use worker::{AbortController, Fetch, Headers, Method, Request, RequestInit};

const PLUGIN_ID: &str = "nacho.cf.http";
const VERSION: &str = "0.1.0";
const LOOP_STATUS_NS: &str = "loop_status";
const ACP_STREAM_HEADER_TIMEOUT_MS: u64 = 20_000;
const GENERIC_STREAM_HEADER_TIMEOUT_MS: u64 = 45_000;
const ACP_STREAM_IDLE_TIMEOUT_MS: u64 = 45_000;
const GENERIC_STREAM_IDLE_TIMEOUT_MS: u64 = 180_000;

pub struct CfHttpPlugin {
    owner: Arc<Owner>,
    streams: crate::stream_cancel::Streams,
    ctx: Mutex<Option<Context>>,
}

fn request_failure(error: worker::Error) -> KernelError {
    KernelError::plugin("http", error.to_string())
}

fn parse_method(value: &str) -> Result<Method, KernelError> {
    Method::all()
        .into_iter()
        .find(|candidate| candidate.as_ref().eq_ignore_ascii_case(value))
        .ok_or_else(|| KernelError::plugin("http_method", format!("unsupported method: {value}")))
}

fn build_headers(map: &BTreeMap<String, String>) -> Result<Headers, KernelError> {
    let headers = Headers::new();
    for (name, value) in map {
        headers.set(name, value).map_err(request_failure)?;
    }
    Ok(headers)
}

fn is_binary_content_type(headers: &BTreeMap<String, String>) -> bool {
    headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        .map(|(_, value)| value.to_ascii_lowercase())
        .is_some_and(|ct| {
            ct.starts_with("application/wasm") || ct.starts_with("application/octet-stream")
        })
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let a = u32::from(chunk[0]);
        let b = chunk.get(1).copied().map_or(0, u32::from);
        let c = chunk.get(2).copied().map_or(0, u32::from);
        let triple = (a << 16) | (b << 8) | c;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn collect_headers(headers: &Headers) -> BTreeMap<String, String> {
    headers.entries().collect()
}

impl CfHttpPlugin {
    pub(crate) fn new(owner: Arc<Owner>) -> Self {
        Self {
            owner,
            streams: Default::default(),
            ctx: Mutex::default(),
        }
    }

    fn context(&self) -> Option<Context> {
        self.ctx
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    async fn fetch_raw(
        req: &RawFetchSpec<'_>,
        signal: &worker::AbortSignal,
    ) -> Result<worker::Response, KernelError> {
        let mut init = RequestInit::new();
        init.with_method(parse_method(req.method)?);
        init.with_headers(build_headers(req.headers)?);
        if req.manual_redirect {
            init.redirect = worker::RequestRedirect::Manual;
        }
        if let Some(body) = req.body {
            init.with_body(Some(body.into()));
        }
        let request = Request::new_with_init(req.url, &init).map_err(request_failure)?;
        Fetch::Request(request)
            .send_with_signal(signal)
            .await
            .map_err(request_failure)
    }

    pub(crate) async fn request(req: http::HttpRequest) -> Result<http::HttpResponse, KernelError> {
        Self::request_with_redirect(req, false).await
    }

    pub(crate) async fn request_no_redirect(
        req: http::HttpRequest,
    ) -> Result<http::HttpResponse, KernelError> {
        Self::request_with_redirect(req, true).await
    }

    async fn request_with_redirect(
        req: http::HttpRequest,
        manual_redirect: bool,
    ) -> Result<http::HttpResponse, KernelError> {
        let timeout_ms = deadline::request_ms(req.timeout_ms);
        let controller = AbortController::default();
        let signal = controller.signal();
        let spec = RawFetchSpec {
            method: &req.method,
            url: &req.url,
            headers: &req.headers,
            body: req.body.as_deref(),
            manual_redirect,
        };
        let work = async {
            let mut response = Self::fetch_raw(&spec, &signal).await?;
            let status = response.status_code();
            let headers = collect_headers(response.headers());
            let body = if is_binary_content_type(&headers) {
                let bytes = response.bytes().await.map_err(request_failure)?;
                encode_base64(&bytes)
            } else {
                response.text().await.map_err(request_failure)?
            };
            Ok(http::HttpResponse {
                status,
                headers,
                body,
            })
        };
        race_timeout(work, timeout_ms, controller).await
    }

    async fn request_stream(
        &self,
        req: http::HttpStreamReq,
    ) -> Result<http::HttpResponse, KernelError> {
        let controller = AbortController::default();
        let signal = controller.signal();
        let work = self.fetch_stream(&req, &signal);
        let result = if req.protocol == "acp-proxy" || req.session_id.is_empty() {
            work.await
        } else {
            self.streams.run(&req.session_id, work).await
        };
        if result.is_err() {
            controller.abort();
        }
        result
    }

    async fn fetch_stream(
        &self,
        req: &http::HttpStreamReq,
        signal: &worker::AbortSignal,
    ) -> Result<http::HttpResponse, KernelError> {
        let header_ms = stream_header_timeout_ms(&req.protocol);
        let spec = RawFetchSpec {
            method: &req.method,
            url: &req.url,
            headers: &req.headers,
            body: req.body.as_deref(),
            manual_redirect: false,
        };
        let mut response = deadline::within(header_ms, Self::fetch_raw(&spec, signal))
            .await
            .ok_or_else(|| KernelError::plugin("http_timeout", "Stream headers timed out"))??;
        let status = response.status_code();
        let headers = collect_headers(response.headers());
        if !(200..300).contains(&status) {
            let body = deadline::within(deadline::DEFAULT_MS, response.text())
                .await
                .ok_or_else(|| KernelError::plugin("http_timeout", "Stream body timed out"))?
                .map_err(request_failure)?;
            return Ok(http::HttpResponse {
                status,
                headers,
                body,
            });
        }
        let line_spec = SseLineSpec {
            session_id: &req.session_id,
            protocol: &req.protocol,
            extractor: req.delta_extractor.as_ref(),
        };
        let body = read_sse_stream(&mut response, self.context(), &line_spec).await?;
        Ok(http::HttpResponse {
            status,
            headers,
            body,
        })
    }
}

struct RawFetchSpec<'a> {
    method: &'a str,
    url: &'a str,
    headers: &'a BTreeMap<String, String>,
    body: Option<&'a str>,
    manual_redirect: bool,
}

fn stream_header_timeout_ms(protocol: &str) -> u64 {
    if protocol == "acp-proxy" {
        ACP_STREAM_HEADER_TIMEOUT_MS
    } else {
        GENERIC_STREAM_HEADER_TIMEOUT_MS
    }
}

fn stream_idle_timeout_ms(protocol: &str) -> u64 {
    if protocol == "acp-proxy" {
        ACP_STREAM_IDLE_TIMEOUT_MS
    } else {
        GENERIC_STREAM_IDLE_TIMEOUT_MS
    }
}

fn abort_timeout(controller: AbortController, ms: u64) -> KernelError {
    controller.abort();
    KernelError::plugin("http_timeout", format!("request timed out after {ms}ms"))
}

async fn race_timeout<T>(
    work: impl Future<Output = Result<T, KernelError>>,
    ms: u64,
    controller: AbortController,
) -> Result<T, KernelError> {
    match deadline::within(ms, work).await {
        Some(Ok(value)) => Ok(value),
        Some(Err(error)) => {
            controller.abort();
            Err(error)
        }
        None => Err(abort_timeout(controller, ms)),
    }
}

struct SseLineSpec<'a> {
    session_id: &'a str,
    protocol: &'a str,
    extractor: Option<&'a http::SseDeltaExtractor>,
}

async fn read_sse_stream(
    response: &mut worker::Response,
    ctx: Option<Context>,
    spec: &SseLineSpec<'_>,
) -> Result<String, KernelError> {
    let Ok(mut stream) = response.stream() else {
        return deadline::within(deadline::DEFAULT_MS, response.text())
            .await
            .ok_or_else(|| KernelError::plugin("http_timeout", "Stream body timed out"))?
            .map_err(request_failure);
    };
    let idle_ms = stream_idle_timeout_ms(spec.protocol);
    let mut raw_body = Vec::new();
    let mut line_start = 0;
    let mut state = ProxyStreamState::default();
    loop {
        let Some(next) = deadline::within(idle_ms, stream.next()).await else {
            return Err(KernelError::plugin(
                "http_timeout",
                format!("SSE stream stalled after {}s without data", idle_ms / 1000),
            ));
        };
        let Some(chunk) = next else {
            break;
        };
        let bytes = chunk.map_err(request_failure)?;
        let offset = raw_body.len();
        raw_body.extend_from_slice(&bytes);
        for (pos, byte) in bytes.iter().enumerate() {
            if *byte != b'\n' {
                continue;
            }
            let end = offset + pos;
            if let Some(ref ctx) = ctx {
                let line = String::from_utf8_lossy(&raw_body[line_start..end]);
                process_sse_line(ctx, spec, line.trim_end_matches('\r'), &mut state).await;
            }
            line_start = end + 1;
        }
        if let Some(ref ctx) = ctx {
            flush_proxy_status(ctx, spec.session_id, &mut state).await;
        }
    }
    if let Some(ctx) = &ctx {
        flush_summary(ctx, spec.session_id, &mut state).await;
    }
    Ok(String::from_utf8_lossy(&raw_body).into_owned())
}

#[derive(Default)]
struct ProxyStreamState {
    last_status: String,
    pending_text: String,
    status: ProxyStatusState,
    pending_detail: Option<String>,
}

async fn flush_proxy_status(ctx: &Context, session_id: &str, state: &mut ProxyStreamState) {
    let Some(detail) = state.pending_detail.take() else {
        return;
    };
    if state.last_status == detail {
        return;
    }
    state.last_status = detail.clone();
    let req = KvPutReq {
        namespace: LOOP_STATUS_NS.to_owned(),
        key: session_id.to_owned(),
        value: json!({
            "running": true,
            "external": true,
            "step": 0,
            "detail": detail,
        }),
    };
    if let Ok(payload) = Payload::json(&req) {
        let _ = ctx.call_service(services::STORAGE, "kv_put", payload).await;
    }
}

async fn emit_input_event(ctx: &Context, session_id: &str, value: &Value) -> bool {
    let (topic, event) = match value["type"].as_str() {
        Some("question" | "question_closed") => (
            topics::AGENT_QUESTION,
            json!({"session_id":session_id, "event":value}),
        ),
        Some("input_delivery") => (
            topics::AGENT_INPUT_DELIVERY,
            json!({
                "session_id":session_id, "id":value["id"],
                "turn_id":value["turn_id"], "delivered":value["delivered"]
            }),
        ),
        _ => return false,
    };
    if let Ok(payload) = Payload::json(&event) {
        let _ = ctx.emit(topic, payload).await;
    }
    true
}

async fn process_sse_line(
    ctx: &Context,
    spec: &SseLineSpec<'_>,
    line: &str,
    state: &mut ProxyStreamState,
) {
    if let Some(delta) = spec.extractor.and_then(|ext| ext.extract_line(line)) {
        if spec.protocol == "acp-proxy" {
            flush_summary(ctx, spec.session_id, state).await;
            state.pending_text.push_str(&delta);
        }
        let event = json!({ "session_id": spec.session_id, "delta": delta });
        if let Ok(payload) = Payload::json(&event) {
            let _ = ctx.emit(topics::AGENT_DELTA, payload).await;
        }
        return;
    }
    if spec.protocol != "acp-proxy" {
        return;
    }
    let Some(data) = line.trim().strip_prefix("data:") else {
        return;
    };
    let Ok(value) = serde_json::from_str::<Value>(data.trim()) else {
        return;
    };
    process_proxy_event(ctx, spec.session_id, &value, state).await;
}

async fn process_proxy_event(
    ctx: &Context,
    session_id: &str,
    value: &Value,
    state: &mut ProxyStreamState,
) {
    if emit_input_event(ctx, session_id, value).await {
        return;
    }
    if value["seq"].is_u64() {
        capture_frame(ctx, session_id, value, state).await;
        return;
    }
    if let Some(kind @ ("compacted" | "compaction_failed" | "compaction_cancelled")) =
        value["type"].as_str()
    {
        flush_summary(ctx, session_id, state).await;
        append_segment(ctx, session_id, kind, json!({})).await;
        return;
    }
    let buffered_first = !state.pending_text.is_empty();
    let boundary = matches!(
        value["type"].as_str(),
        Some("assistant_segment" | "tool_call" | "tool_result" | "status" | "done" | "error")
    );
    if boundary && !buffered_first {
        flush_summary(ctx, session_id, state).await;
    }
    if let Some(segment) = take_proxy_segment(value, &mut state.pending_text) {
        let payload = json!({ "role": "assistant", "content": segment });
        append_segment(ctx, session_id, "assistant_message", payload).await;
    }
    if boundary && buffered_first {
        flush_summary(ctx, session_id, state).await;
    }
    if let Some(detail) = state.status.apply(value) {
        state.pending_detail = Some(detail);
    }
}

async fn capture_frame(ctx: &Context, sid: &str, value: &Value, state: &mut ProxyStreamState) {
    match value["type"].as_str() {
        Some("assistant_snapshot") => {
            state.pending_text = value["text"].as_str().unwrap_or_default().to_owned();
            let event = json!({"session_id":sid,"text":&state.pending_text,"replace":true});
            if let Ok(payload) = Payload::json(&event) {
                let _ = ctx.emit(topics::AGENT_DELTA, payload).await;
            }
        }
        Some("assistant_segment") => state.pending_text.clear(),
        Some("reasoning_summary") => state.status.reasoning.clear(),
        _ => {}
    }
    if let Some(
        kind @ ("assistant_message"
        | "reasoning_summary"
        | "agent_activity"
        | "tool_call"
        | "tool_update"
        | "tool_result"
        | "compacted"
        | "compaction_failed"
        | "compaction_cancelled"),
    ) = value["event_kind"].as_str()
    {
        append_segment(ctx, sid, kind, value.clone()).await;
    }
    if let Some(detail) = state.status.apply(value) {
        state.pending_detail = Some(detail);
    }
}

fn take_proxy_segment(val: &Value, pending_text: &mut String) -> Option<String> {
    match val.get("type").and_then(Value::as_str)? {
        "assistant_segment" => {
            let buffered = std::mem::take(pending_text);
            let text = val
                .get("text")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned)
                .unwrap_or(buffered);
            (!text.trim().is_empty()).then_some(text)
        }
        "tool_call" => {
            let buffered = std::mem::take(pending_text);
            (!buffered.trim().is_empty()).then_some(buffered)
        }
        _ => None,
    }
}

async fn flush_summary(ctx: &Context, session_id: &str, state: &mut ProxyStreamState) {
    let summary = std::mem::take(&mut state.status.reasoning);
    if !summary.trim().is_empty() {
        let payload = json!({ "content": summary });
        append_segment(ctx, session_id, "reasoning_summary", payload).await;
    }
}

async fn append_segment(ctx: &Context, session_id: &str, kind: &str, payload: Value) {
    let req = nacho_contracts::session::AppendEventReq {
        session_id: session_id.to_owned(),
        kind: kind.to_owned(),
        payload,
    };
    if let Ok(payload) = Payload::json(&req) {
        let _ = ctx
            .call_service(services::SESSION, "append_event", payload)
            .await;
    }
}

const PROXY_REASONING_LABEL_CHARS: usize = 110;

#[derive(Default)]
struct ProxyStatusState {
    reasoning: String,
}

impl ProxyStatusState {
    fn apply(&mut self, val: &Value) -> Option<String> {
        match val.get("type").and_then(Value::as_str)? {
            "status" => self.apply_status(val),
            "thinking" => self.apply_thinking(val),
            "tool_call" if val["source"] == "session_mcp" => None,
            "tool_call" => {
                self.reasoning.clear();
                let tool = val
                    .get("tool")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("tool");
                Some(format_proxy_tool_status(tool))
            }
            "tool_result" => {
                self.reasoning.clear();
                Some("Thinking...".to_owned())
            }
            _ => None,
        }
    }

    fn apply_status(&mut self, val: &Value) -> Option<String> {
        let detail = val
            .get("detail")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        self.reasoning.clear();
        Some(detail.to_owned())
    }

    fn apply_thinking(&mut self, val: &Value) -> Option<String> {
        if val.get("kind").and_then(Value::as_str) == Some("raw") {
            return Some("Thinking...".to_owned());
        }
        let delta = val.get("detail").and_then(Value::as_str)?;
        if delta.is_empty() {
            return None;
        }
        if delta.starts_with(self.reasoning.as_str()) && delta.len() > self.reasoning.len() {
            self.reasoning = delta.to_owned();
        } else if delta == self.reasoning.as_str() {
            return None;
        } else {
            self.reasoning.push_str(delta);
        }
        proxy_reasoning_label(&self.reasoning).map(|label| format!("Thinking: {label}"))
    }
}

fn proxy_reasoning_label(text: &str) -> Option<String> {
    let paragraph = text.rsplit(['\n', '\r']).next()?.trim();
    if paragraph.is_empty() {
        return None;
    }
    let collapsed = paragraph.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = collapsed.chars().count();
    if count <= PROXY_REASONING_LABEL_CHARS {
        return Some(collapsed);
    }
    let head: String = collapsed
        .chars()
        .take(PROXY_REASONING_LABEL_CHARS)
        .collect();
    Some(format!("{head}…"))
}

fn format_proxy_tool_status(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.contains(' ') {
        if trimmed.ends_with("...") || trimmed.ends_with('…') {
            return trimmed.to_owned();
        }
        return format!("{trimmed}...");
    }
    let clean = strip_mcp_tool_prefix(trimmed);
    match clean {
        "read_file" => "Reading file...".to_owned(),
        "write_file" => "Writing file...".to_owned(),
        "edit_file" => "Editing file...".to_owned(),
        "glob" | "list_dir" | "list_files" => "Searching files...".to_owned(),
        "grep" | "search_files" => "Searching code...".to_owned(),
        "web_search" | "webSearch" | "WebSearch" | "search_web" => "Searching the web...".to_owned(),
        "web_fetch" | "webFetch" | "WebFetch" => "Reading web page...".to_owned(),
        "run_command" => "Running command...".to_owned(),
        "code_exec" => "Running code...".to_owned(),
        other => format!("Running {other}..."),
    }
}

fn strip_mcp_tool_prefix(name: &str) -> &str {
    if let Some(rest) = name.strip_prefix("mcp__")
        && let Some((_, tail)) = rest.split_once("__")
        && !tail.is_empty()
    {
        return tail;
    }
    if let Some((_, tail)) = name.rsplit_once('.')
        && !tail.is_empty()
    {
        return tail;
    }
    if let Some(tail) = name.strip_prefix("nacho_")
        && !tail.is_empty()
    {
        return tail;
    }
    name
}

async fn dispatch(
    plugin: &CfHttpPlugin,
    caller: &Caller,
    method: &str,
    input: Payload,
) -> Result<Payload, KernelError> {
    match method {
        "request" => {
            let req: http::HttpRequest = input.parse_json()?;
            let plan = plugin.owner.plan(
                caller,
                &req.method,
                &req.url,
                Some(deadline::request_ms(req.timeout_ms)),
            )?;
            Payload::json(&plugin.owner.run(plan, CfHttpPlugin::request(req)).await?)
        }
        "request_no_redirect" => {
            let req: http::HttpRequest = input.parse_json()?;
            let plan = plugin.owner.plan(
                caller,
                &req.method,
                &req.url,
                Some(deadline::request_ms(req.timeout_ms)),
            )?;
            Payload::json(&plugin.owner.run(plan, CfHttpPlugin::request_no_redirect(req)).await?)
        }
        "request_stream" => {
            let req: http::HttpStreamReq = input.parse_json()?;
            let plan = plugin.owner.plan(caller, &req.method, &req.url, None)?;
            Payload::json(&plugin.owner.run(plan, plugin.request_stream(req)).await?)
        }
        other => Err(KernelError::plugin("unknown_method", other)),
    }
}

impl PluginInstance for CfHttpPlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: PLUGIN_ID.to_owned(),
            version: VERSION.to_owned(),
            provides: vec![services::HTTP.to_owned()],
            requires: Vec::new(),
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.subscribe(topics::AGENT_CANCEL_REQUESTED)?;
            ctx.provide_service(services::HTTP)?;
            *self
                .ctx
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(ctx);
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

    fn on_event<'a>(
        &'a self,
        topic: &'a str,
        data: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            if topic == topics::AGENT_CANCEL_REQUESTED {
                let req = data.parse_json::<nacho_contracts::tools::CancelTurnReq>()?;
                self.streams.cancel(&req.session_id);
            }
            Ok(())
        })
    }

    fn invoke_service_with_caller<'a>(
        &'a self,
        caller: &'a Caller,
        _service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(dispatch(self, caller, method, input))
    }
}
