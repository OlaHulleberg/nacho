mod exec;
mod replay;
mod snapshot;
mod watch;
use replay::Replay;
pub(crate) use watch::WatchStage;

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use futures_util::StreamExt;
use nacho_contracts::exec::ExecStreams;
use nacho_contracts::http::{
    HttpMultipartPart, HttpMultipartRequest, HttpRequest, HttpResponse, HttpStreamReq,
    HttpWatchReq, SseDeltaExtractor,
};
use nacho_contracts::session::{AppendEventReq, SessionEvent};
use nacho_contracts::storage::{KvDeleteReq, KvGetReq, KvGetRes, KvMutation, KvPutReq};
use nacho_contracts::tools::TurnStatusRes;
use nacho_contracts::{services, topics};
use nacho_kernel::{BoxFuture, Caller, Context, KernelError, Manifest, Payload, PluginInstance};
use serde_json::{Value, json};

const PLUGIN_ID: &str = "nacho.host.http-local";
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const ACP_STREAM_HEADER_TIMEOUT: Duration = Duration::from_secs(20);
const TURN_STREAM_HEADER_TIMEOUT: Duration = Duration::from_secs(45);
const DEFAULT_STREAM_HEADER_TIMEOUT: Duration = Duration::from_secs(120);
const KEEPALIVE_STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(90);
const DEFAULT_STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(180);
const FLUSH_INTERVAL: Duration = Duration::from_millis(10);
const CANCEL_CHECK_INTERVAL: Duration = Duration::from_millis(200);
const STREAM_NS: &str = "loop_stream";
const EXEC_STREAM_NS: &str = "exec_stream";
const CANCEL_NS: &str = "loop_cancel";
const MAX_EXEC_STREAM_BYTES: usize = 16_384;

pub struct LocalHttpPlugin {
    client: reqwest::Client,
    ctx: Mutex<Option<Context>>,
    watches: watch::Watches,
    active_turn_streams: Arc<Mutex<HashMap<String, usize>>>,
}

impl LocalHttpPlugin {
    pub fn new() -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(DEFAULT_CONNECT_TIMEOUT)
            .tcp_nodelay(true)
            .pool_idle_timeout(Duration::from_secs(90))
            .http2_keep_alive_interval(Some(Duration::from_secs(30)))
            .http2_keep_alive_while_idle(true)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            client,
            ctx: Mutex::new(None),
            watches: watch::Watches::default(),
            active_turn_streams: Arc::default(),
        }
    }

    fn context(&self) -> Option<Context> {
        self.ctx
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    async fn request(&self, input: Payload) -> Result<Payload, KernelError> {
        let request: HttpRequest = input.parse_json()?;
        let mut builder = Self::build_request(
            &self.client,
            &request.method,
            &request.url,
            &request.headers,
            request.body,
        )?;
        if let Some(ms) = request.timeout_ms.filter(|&v| v > 0) {
            builder = builder.timeout(Duration::from_millis(ms));
        }
        let response = builder.send().await.map_err(|err| {
            log_http_failure(&request.method, &request.url, &err);
            http_err(err)
        })?;
        let status = response.status().as_u16();
        if status >= 500 {
            log_http_server_error(&request.method, &request.url, status);
        }
        let headers = collect_headers(response.headers());
        let body = if is_binary_response(&headers, &request.url) {
            let bytes = response.bytes().await.map_err(|err| {
                log_http_failure(&request.method, &request.url, &err);
                http_err(err)
            })?;
            base64::engine::general_purpose::STANDARD.encode(bytes)
        } else {
            response.text().await.map_err(|err| {
                log_http_failure(&request.method, &request.url, &err);
                http_err(err)
            })?
        };
        Payload::json(&HttpResponse {
            status,
            headers,
            body,
        })
    }

    async fn request_multipart(&self, input: Payload) -> Result<Payload, KernelError> {
        let request: HttpMultipartRequest = input.parse_json()?;
        let boundary = generate_multipart_boundary()?;
        let body = encode_multipart_body(&boundary, &request.parts)?;
        let mut headers = request.headers;
        headers.insert(
            "content-type".to_owned(),
            format!("multipart/form-data; boundary={boundary}"),
        );
        let mut builder =
            Self::build_request(&self.client, &request.method, &request.url, &headers, None)?;
        builder = builder.body(body);
        if let Some(ms) = request.timeout_ms.filter(|&v| v > 0) {
            builder = builder.timeout(Duration::from_millis(ms));
        }
        let response = builder.send().await.map_err(|err| {
            log_http_failure(&request.method, &request.url, &err);
            http_err(err)
        })?;
        let status = response.status().as_u16();
        if status >= 500 {
            log_http_server_error(&request.method, &request.url, status);
        }
        let resp_headers = collect_headers(response.headers());
        let resp_body = response.text().await.map_err(|err| {
            log_http_failure(&request.method, &request.url, &err);
            http_err(err)
        })?;
        Payload::json(&HttpResponse {
            status,
            headers: resp_headers,
            body: resp_body,
        })
    }

    async fn request_stream(&self, input: Payload) -> Result<Payload, KernelError> {
        let mut req: HttpStreamReq = input.parse_json()?;
        let _writer = self.begin_turn_stream(&req).await?;
        let response = self.send_stream(&mut req).await?;
        let status = response.status().as_u16();
        if status >= 500 {
            log_http_server_error(&req.method, &req.url, status);
        }
        let mut headers = collect_headers(response.headers());
        if !(200..300).contains(&status) {
            let body = response.text().await.map_err(|err| {
                log_http_failure(&req.method, &req.url, &err);
                http_err(err)
            })?;
            return Payload::json(&HttpResponse {
                status,
                headers,
                body,
            });
        }
        let spec = StreamSpec {
            session_id: &req.session_id,
            protocol: &req.protocol,
            extractor: req.delta_extractor.as_ref(),
            replay: Replay::for_stream(&self.client, &req),
            passive: false,
        };
        let tracker = stream_body(response, self.context(), &spec).await?;
        if tracker.caught_up {
            headers.insert("x-nacho-replay-caught-up".to_owned(), "1".to_owned());
        }
        let body = String::from_utf8_lossy(&tracker.raw_body).into_owned();
        Payload::json(&HttpResponse {
            status,
            headers,
            body,
        })
    }

    async fn send_stream(&self, req: &mut HttpStreamReq) -> Result<reqwest::Response, KernelError> {
        let header_timeout = stream_header_timeout(&req.protocol);
        let send_fut = Self::build_request(
            &self.client,
            &req.method,
            &req.url,
            &req.headers,
            req.body.take(),
        )?
        .send();
        tokio::time::timeout(header_timeout, send_fut)
            .await
            .map_err(|_| {
                KernelError::plugin(
                    "http_timeout",
                    format!(
                        "request timed out after {}s waiting for response headers: {}",
                        header_timeout.as_secs(),
                        req.url
                    ),
                )
            })?
            .map_err(|err| {
                log_http_failure(&req.method, &req.url, &err);
                http_err(err)
            })
    }

    fn build_request(
        client: &reqwest::Client,
        method: &str,
        url: &str,
        headers: &BTreeMap<String, String>,
        body: Option<String>,
    ) -> Result<reqwest::RequestBuilder, KernelError> {
        let method = reqwest::Method::from_bytes(method.as_bytes()).map_err(header_err)?;
        let mut builder = client.request(method, url);
        for (name, value) in headers {
            let name =
                reqwest::header::HeaderName::from_bytes(name.as_bytes()).map_err(header_err)?;
            let value = reqwest::header::HeaderValue::from_str(value).map_err(header_err)?;
            builder = builder.header(name, value);
        }
        if let Some(body) = body {
            builder = builder.body(body);
        }
        Ok(builder)
    }
}

impl Default for LocalHttpPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginInstance for LocalHttpPlugin {
    fn icon(&self) -> Option<&'static str> {
        Some(include_str!("icons/http_local.svg"))
    }

    fn describe(&self) -> Manifest {
        Manifest {
            id: PLUGIN_ID.to_owned(),
            version: "0.1.0".to_owned(),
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
            ctx.provide_service(services::HTTP)?;
            ctx.subscribe(topics::PLUGIN_DEACTIVATED)?;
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
            self.watches.cancel_all();
            Ok(())
        })
    }

    fn on_event<'a>(
        &'a self,
        topic: &'a str,
        data: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            if topic == topics::PLUGIN_DEACTIVATED {
                #[derive(serde::Deserialize)]
                struct Deactivated {
                    plugin_id: String,
                }
                let event: Deactivated = data.parse_json()?;
                self.watches.cancel_owner(&event.plugin_id);
            }
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        self.invoke_service_with_caller(&Caller::Host, service, method, input)
    }

    fn invoke_service_with_caller<'a>(
        &'a self,
        caller: &'a Caller,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            if service != services::HTTP {
                return Err(KernelError::ServiceNotFound(service.to_owned()));
            }
            match method {
                "watch" => self.watch(caller, input),
                "unwatch" => self.unwatch(caller, input),
                "stream_state" => self.stream_state(input),
                "request" => self.request(input).await,
                "request_multipart" => self.request_multipart(input).await,
                "request_stream" => self.request_stream(input).await,
                "replay_session" => {
                    let ctx = self
                        .context()
                        .ok_or_else(|| KernelError::plugin("http", "Not mounted"))?;
                    let replay = Replay {
                        client: &self.client,
                        request: input.parse_json()?,
                    };
                    replay.catch_up(&ctx).await?;
                    Payload::json(&Value::Null)
                }
                other => Err(KernelError::plugin(
                    "unknown_method",
                    format!("unknown http method: {other}"),
                )),
            }
        })
    }
}

struct StreamSpec<'a> {
    session_id: &'a str,
    protocol: &'a str,
    extractor: Option<&'a SseDeltaExtractor>,
    replay: Option<Replay<'a>>,
    passive: bool,
}

struct StreamTracker {
    raw_body: Vec<u8>,
    line_start: usize,
    drafts: BTreeMap<String, String>,
    pending_deltas: BTreeMap<String, String>,
    exec_drafts: BTreeMap<String, ExecStreams>,
    pending_exec: BTreeMap<String, exec::Pending>,
    cursors: BTreeMap<String, u64>,
    frames: Vec<TurnFrame>,
    terminal: Option<(&'static str, Option<String>)>,
    caught_up: bool,
    pending_status: Option<KvPutReq>,
    pending_segments: Vec<AppendEventReq>,
    last_proxy_status: String,
    proxy_status: ProxyStatusState,
    last_flush: Instant,
    last_cancel_check: Instant,
}

impl StreamTracker {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            raw_body: Vec::new(),
            line_start: 0,
            drafts: BTreeMap::new(),
            pending_deltas: BTreeMap::new(),
            exec_drafts: BTreeMap::new(),
            pending_exec: BTreeMap::new(),
            cursors: BTreeMap::new(),
            frames: Vec::new(),
            terminal: None,
            caught_up: false,
            pending_status: None,
            pending_segments: Vec::new(),
            last_proxy_status: String::new(),
            proxy_status: ProxyStatusState::default(),
            last_flush: now.checked_sub(FLUSH_INTERVAL).unwrap_or(now),
            last_cancel_check: now,
        }
    }

    fn has_pending_output(&self) -> bool {
        !self.pending_deltas.is_empty() || !self.pending_exec.is_empty()
    }

    fn push_chunk(&mut self, bytes: &[u8], spec: &StreamSpec<'_>) {
        let offset = self.raw_body.len();
        self.raw_body.extend_from_slice(bytes);
        for (i, byte) in bytes.iter().enumerate() {
            if *byte == b'\n' {
                let end = offset + i;
                let line =
                    String::from_utf8_lossy(&self.raw_body[self.line_start..end]).into_owned();
                self.line_start = end + 1;
                self.handle_line(line.trim_end_matches('\r'), spec);
            }
        }
        if spec.passive {
            self.raw_body.drain(..self.line_start);
            self.line_start = 0;
        }
    }

    fn handle_line(&mut self, line: &str, spec: &StreamSpec<'_>) {
        if spec.protocol == "nacho-turn" {
            if let Some(data) = line.trim().strip_prefix("data:")
                && let Ok(frame) = serde_json::from_str(data)
            {
                self.frames.push(frame);
            }
            return;
        }
        if let Some(delta) = spec.extractor.and_then(|ext| ext.extract_line(line)) {
            self.capture_summary(spec.session_id);
            self.push_delta(spec.session_id.to_owned(), &delta);
            return;
        }
        if spec.protocol == "acp-proxy"
            && let Some(data) = line.trim().strip_prefix("data:")
            && let Ok(value) = serde_json::from_str::<Value>(data)
        {
            self.capture_proxy_segment(&value, spec.session_id);
            if let Some(detail) = self.proxy_status.apply(&value)
                && self.last_proxy_status != detail
            {
                self.last_proxy_status = detail.clone();
                self.pending_status = Some(KvPutReq {
                    namespace: "loop_status".to_owned(),
                    key: spec.session_id.to_owned(),
                    value: json!({
                        "running": true,
                        "external": true,
                        "step": 0,
                        "detail": detail,
                    }),
                });
            }
        }
    }

    fn capture_summary(&mut self, sid: &str) {
        let summary = std::mem::take(&mut self.proxy_status.reasoning);
        if !summary.trim().is_empty() {
            self.pending_segments.push(AppendEventReq {
                session_id: sid.to_owned(),
                kind: "reasoning_summary".to_owned(),
                payload: json!({ "content": summary }),
            });
        }
    }

    fn capture_proxy_segment(&mut self, val: &Value, sid: &str) {
        let kind = val.get("type").and_then(Value::as_str);
        if kind == Some("input_delivery") {
            self.pending_segments.push(AppendEventReq {
                session_id: sid.to_owned(),
                kind: "input_delivery".to_owned(),
                payload: json!({"session_id":sid, "id":val["id"], "turn_id":val["turn_id"],
                    "delivered":val["delivered"]}),
            });
            return;
        }
        if matches!(kind, Some("tool_result" | "status" | "done" | "error")) {
            self.capture_summary(sid);
            return;
        }
        let buffered_first = self.drafts.contains_key(sid);
        let segment = match kind {
            Some("assistant_segment") => {
                let buffered = self.drafts.remove(sid).unwrap_or_default();
                self.pending_deltas.remove(sid);
                val.get("text")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_owned)
                    .unwrap_or(buffered)
            }
            Some("tool_call") => {
                let buffered = self.drafts.remove(sid).unwrap_or_default();
                self.pending_deltas.remove(sid);
                buffered
            }
            _ => return,
        };
        if !buffered_first {
            self.capture_summary(sid);
        }
        if !segment.trim().is_empty() {
            self.pending_segments.push(AppendEventReq {
                session_id: sid.to_owned(),
                kind: "assistant_message".to_owned(),
                payload: json!({ "role": "assistant", "content": segment }),
            });
        }
        if buffered_first {
            self.capture_summary(sid);
        }
    }

    fn push_delta(&mut self, sid: String, delta: &str) {
        self.drafts.entry(sid.clone()).or_default().push_str(delta);
        self.pending_deltas.entry(sid).or_default().push_str(delta);
    }
}

#[derive(serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum TurnFrame {
    Snapshot(snapshot::Snapshot),
    Done {
        #[serde(default)]
        seq: Option<u64>,
        #[serde(default)]
        has_children: Option<bool>,
    },
    Error {
        message: Option<String>,
    },
    Idle,
    Status {
        status: TurnStatusRes,
    },
    Event {
        event: SessionEvent,
    },
    Delta {
        session_id: Option<String>,
        delta: String,
    },
    ExecOutput(exec::Chunk),
}

fn trim_head(text: &mut String, max_bytes: usize) {
    if text.len() <= max_bytes {
        return;
    }
    let mut start = text.len() - max_bytes;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text.drain(..start);
}

const PROXY_REASONING_LABEL_CHARS: usize = 110;

#[derive(Default)]
struct ProxyStatusState {
    reasoning: String,
}

impl ProxyStatusState {
    #[cfg(test)]
    fn apply_line(&mut self, line: &str) -> Option<String> {
        let data = line.trim().strip_prefix("data:")?.trim();
        self.apply(&serde_json::from_str(data).ok()?)
    }

    fn apply(&mut self, val: &Value) -> Option<String> {
        match val.get("type").and_then(Value::as_str)? {
            "status" => self.apply_status(val),
            "thinking" => self.apply_thinking(val),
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
            return None;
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
        proxy_reasoning_label(&self.reasoning)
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
        "web_search" => "Searching the web...".to_owned(),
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

fn stream_header_timeout(protocol: &str) -> Duration {
    match protocol {
        "acp-proxy" => ACP_STREAM_HEADER_TIMEOUT,
        "nacho-turn" => TURN_STREAM_HEADER_TIMEOUT,
        _ => DEFAULT_STREAM_HEADER_TIMEOUT,
    }
}

fn stream_idle_timeout(protocol: &str) -> Duration {
    match protocol {
        "acp-proxy" | "nacho-turn" => KEEPALIVE_STREAM_IDLE_TIMEOUT,
        _ => DEFAULT_STREAM_IDLE_TIMEOUT,
    }
}

enum StreamStep<I> {
    Chunk(I),
    Eof,
    Cancelled,
    TimedOut,
}

async fn next_stream_step<S>(
    stream: &mut S,
    ctx: Option<&Context>,
    session_id: &str,
    idle_timeout: Duration,
    last_activity: Instant,
) -> StreamStep<S::Item>
where
    S: futures_util::Stream + Unpin,
{
    loop {
        let remaining = idle_timeout.saturating_sub(last_activity.elapsed());
        if remaining.is_zero() {
            return StreamStep::TimedOut;
        }
        let step_wait = if ctx.is_some() {
            remaining.min(CANCEL_CHECK_INTERVAL)
        } else {
            remaining
        };
        match tokio::time::timeout(step_wait, stream.next()).await {
            Ok(Some(chunk)) => return StreamStep::Chunk(chunk),
            Ok(None) => return StreamStep::Eof,
            Err(_) => {
                if let Some(ctx) = ctx
                    && is_cancelled(ctx, session_id).await
                {
                    return StreamStep::Cancelled;
                }
            }
        }
    }
}

async fn stream_body(
    response: reqwest::Response,
    ctx: Option<Context>,
    spec: &StreamSpec<'_>,
) -> Result<StreamTracker, KernelError> {
    let mut stream = response.bytes_stream();
    let mut tracker = StreamTracker::new();
    let idle_timeout = stream_idle_timeout(spec.protocol);
    let mut last_activity = Instant::now();
    loop {
        let next = next_stream_step(
            &mut stream,
            ctx.as_ref().filter(|_| !spec.passive),
            spec.session_id,
            idle_timeout,
            last_activity,
        );
        let step = if let Some(ctx) = &ctx && tracker.has_pending_output() {
            let wait = FLUSH_INTERVAL.saturating_sub(tracker.last_flush.elapsed());
            let Ok(step) = tokio::time::timeout(wait, next).await else {
                flush_pending(ctx, &mut tracker).await;
                continue;
            };
            step
        } else {
            next.await
        };
        match step {
            StreamStep::Chunk(next) => {
                let bytes = next.map_err(http_err)?;
                last_activity = Instant::now();
                tracker.push_chunk(&bytes, spec);
                if let Some(ref ctx) = ctx
                    && tick_stream(ctx, spec, &mut tracker).await?
                {
                    break;
                }
            }
            StreamStep::Eof | StreamStep::Cancelled => break,
            StreamStep::TimedOut => {
                if let Some(ref ctx) = ctx {
                    flush_pending(ctx, &mut tracker).await;
                }
                return Err(KernelError::plugin(
                    "http_timeout",
                    format!(
                        "stream stalled after {}s without data",
                        idle_timeout.as_secs()
                    ),
                ));
            }
        }
    }
    if let Some(ref ctx) = ctx {
        tracker.capture_summary(spec.session_id);
        flush_segments(ctx, &mut tracker).await?;
        flush_pending(ctx, &mut tracker).await;
    }
    Ok(tracker)
}

async fn tick_stream(
    ctx: &Context,
    spec: &StreamSpec<'_>,
    tracker: &mut StreamTracker,
) -> Result<bool, KernelError> {
    if let Some(replay) = &spec.replay {
        flush_frames(ctx, tracker, replay, !spec.passive).await?;
    }
    if !tracker.pending_segments.is_empty() {
        flush_segments(ctx, tracker).await?;
    }
    if let Some(status) = tracker.pending_status.take() {
        ctx.call_service(services::STORAGE, "kv_put", Payload::json(&status)?)
            .await?;
        let _ = ctx
            .emit(
                topics::UI_UPDATED,
                Payload::json(&json!({"kind":"status","session_id":spec.session_id}))?,
            )
            .await;
    }
    if tracker.has_pending_output() && tracker.last_flush.elapsed() >= FLUSH_INTERVAL {
        flush_pending(ctx, tracker).await;
    }
    if spec.passive {
        return Ok(tracker.terminal.is_some());
    }
    if tracker.last_cancel_check.elapsed() >= CANCEL_CHECK_INTERVAL {
        tracker.last_cancel_check = Instant::now();
        return Ok(is_cancelled(ctx, spec.session_id).await);
    }
    Ok(false)
}

async fn flush_segments(
    ctx: &Context,
    tracker: &mut StreamTracker,
) -> Result<(), KernelError> {
    for req in std::mem::take(&mut tracker.pending_segments) {
        if req.kind == "input_delivery" {
            let _ = ctx
                .emit(topics::AGENT_INPUT_DELIVERY, Payload::json(&req.payload)?)
                .await;
            continue;
        }
        let _ = ctx
            .call_service(services::SESSION, "append_event", Payload::json(&req)?)
            .await;
        if req.kind == "assistant_message" && !tracker.drafts.contains_key(&req.session_id) {
            clear_draft(ctx, tracker, &req.session_id).await?;
        }
    }
    Ok(())
}

async fn flush_pending(ctx: &Context, tracker: &mut StreamTracker) {
    if !tracker.pending_deltas.is_empty() {
        flush_deltas(ctx, tracker).await;
    }
    if !tracker.pending_exec.is_empty() {
        exec::flush(ctx, tracker).await;
    }
}

async fn flush_frames(
    ctx: &Context,
    tracker: &mut StreamTracker,
    replay: &Replay<'_>,
    live: bool,
) -> Result<(), KernelError> {
    let root = &replay.request.session_id;
    let target = |id: Option<String>| {
        id.filter(|id| !id.is_empty())
            .unwrap_or_else(|| root.clone())
    };
    for frame in std::mem::take(&mut tracker.frames) {
        match frame {
            TurnFrame::Snapshot(snapshot) => snapshot.apply(ctx, tracker, replay).await?,
            TurnFrame::Done { seq, has_children } => {
                tracker.caught_up = seq.is_some_and(|done_seq| {
                    has_children == Some(false) && tracker.cursors.get(root) == Some(&done_seq)
                });
                tracker.terminal = Some(("done", None));
            }
            TurnFrame::Idle => tracker.terminal = Some(("idle", None)),
            TurnFrame::Error { message } => tracker.terminal = Some(("error", message)),
            TurnFrame::Status { status } if status.session_id == *root => {
                tracker.pending_status = Some(KvPutReq {
                    namespace: "loop_status".to_owned(),
                    key: root.clone(),
                    value: json!(status),
                });
            }
            TurnFrame::Event { event } => {
                let sid = event.session_id.clone();
                let keep_draft = matches!(
                    event.kind.as_str(),
                    "usage_recorded" | "context_updated" | "reasoning_summary"
                );
                if replay.live(ctx, &mut tracker.cursors, &event, live).await? && !keep_draft {
                    exec::clear(ctx, tracker, &event).await?;
                    clear_draft(ctx, tracker, &sid).await?;
                }
            }
            TurnFrame::Delta { session_id, delta } if !delta.is_empty() => {
                tracker.push_delta(target(session_id), &delta);
            }
            TurnFrame::ExecOutput(mut output) if !output.chunk.is_empty() => {
                let sid = target(output.session_id.take());
                exec::push(tracker, sid, output);
            }
            _ => {}
        }
        if tracker.terminal.is_some() {
            break;
        }
    }
    Ok(())
}

async fn clear_draft(
    ctx: &Context,
    tracker: &mut StreamTracker,
    sid: &str,
) -> Result<(), KernelError> {
    tracker.drafts.remove(sid);
    tracker.pending_deltas.remove(sid);
    snapshot::write(ctx, STREAM_NS, sid, None).await?;
    let payload = Payload::json(&json!({ "kind": "stream_event", "session_id": sid }))?;
    let _ = ctx.emit(topics::UI_UPDATED, payload).await;
    Ok(())
}

async fn flush_deltas(ctx: &Context, tracker: &mut StreamTracker) {
    let deltas = std::mem::take(&mut tracker.pending_deltas);
    tracker.last_flush = Instant::now();
    for (sid, delta) in deltas {
        let draft = tracker.drafts.get(&sid).cloned().unwrap_or_default();
        let put = KvPutReq {
            namespace: STREAM_NS.to_owned(),
            key: sid.clone(),
            value: Value::String(draft.clone()),
        };
        if let Ok(payload) = Payload::json(&KvMutation::ephemeral(put)) {
            let _ = ctx.call_service(services::STORAGE, "kv_put", payload).await;
        }
        let event = json!({
            "session_id": &sid,
            "delta": delta,
            "text": draft,
        });
        if let Ok(payload) = Payload::json(&event) {
            let _ = ctx.emit(topics::AGENT_DELTA, payload).await;
        }
        if let Ok(payload) = Payload::json(&json!({ "kind": "stream", "session_id": &sid })) {
            let _ = ctx.emit(topics::UI_UPDATED, payload).await;
        }
    }
}

async fn is_cancelled(ctx: &Context, session_id: &str) -> bool {
    let req = KvGetReq {
        namespace: CANCEL_NS.to_owned(),
        key: session_id.to_owned(),
    };
    let Ok(payload) = Payload::json(&req) else {
        return false;
    };
    let Ok(out) = ctx.call_service(services::STORAGE, "kv_get", payload).await else {
        return false;
    };
    out.parse_json::<KvGetRes>()
        .is_ok_and(|res| res.value.is_some())
}

fn is_binary_response(headers: &BTreeMap<String, String>, url: &str) -> bool {
    let url_path = url.split('?').next().unwrap_or(url);
    if url_path.ends_with(".wasm") || url_path.ends_with(".tar.gz") {
        return true;
    }
    headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        .map(|(_, value)| value.to_ascii_lowercase())
        .is_some_and(|ct| ct.contains("wasm") || ct.contains("octet-stream"))
}

fn generate_multipart_boundary() -> Result<String, KernelError> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes)
        .map_err(|err| KernelError::plugin("http_multipart", err.to_string()))?;
    let mut hex = String::with_capacity(32);
    for b in bytes {
        hex.push_str(&format!("{b:02x}"));
    }
    Ok(format!("----NachoMultipart{hex}"))
}

fn encode_multipart_body(
    boundary: &str,
    parts: &[HttpMultipartPart],
) -> Result<Vec<u8>, KernelError> {
    let mut out = Vec::new();
    for part in parts {
        out.extend_from_slice(b"--");
        out.extend_from_slice(boundary.as_bytes());
        out.extend_from_slice(b"\r\nContent-Disposition: form-data; name=\"");
        out.extend_from_slice(escape_disposition_value(&part.name).as_bytes());
        out.push(b'"');
        if let Some(filename) = part.filename.as_deref() {
            out.extend_from_slice(b"; filename=\"");
            out.extend_from_slice(escape_disposition_value(filename).as_bytes());
            out.push(b'"');
        }
        out.extend_from_slice(b"\r\n");
        if let Some(ct) = part.content_type.as_deref() {
            out.extend_from_slice(b"Content-Type: ");
            out.extend_from_slice(ct.as_bytes());
            out.extend_from_slice(b"\r\n");
        }
        out.extend_from_slice(b"\r\n");
        if let Some(b64) = part.body_base64.as_deref() {
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(b64)
                .map_err(|err| {
                    KernelError::plugin(
                        "http_multipart",
                        format!("invalid base64 in multipart part `{}`: {err}", part.name),
                    )
                })?;
            out.extend_from_slice(&decoded);
        } else if let Some(text) = part.body.as_deref() {
            out.extend_from_slice(text.as_bytes());
        }
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"--");
    out.extend_from_slice(boundary.as_bytes());
    out.extend_from_slice(b"--\r\n");
    Ok(out)
}

fn escape_disposition_value(raw: &str) -> String {
    raw.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace(['\r', '\n'], "")
}

fn collect_headers(headers: &reqwest::header::HeaderMap) -> BTreeMap<String, String> {
    headers
        .iter()
        .map(|(name, value)| {
            (
                name.as_str().to_owned(),
                String::from_utf8_lossy(value.as_bytes()).into_owned(),
            )
        })
        .collect()
}

fn log_http_failure(method: &str, url: &str, error: &reqwest::Error) {
    let safe_url = crate::diagnostics::sanitize_url_for_log(url);
    tracing::warn!(
        method = method,
        url = %safe_url,
        timeout = error.is_timeout(),
        error = %error,
        "http request failed"
    );
}

fn log_http_server_error(method: &str, url: &str, status: u16) {
    let safe_url = crate::diagnostics::sanitize_url_for_log(url);
    tracing::warn!(
        method = method,
        url = %safe_url,
        status = status,
        "http request returned server error"
    );
}

fn http_err(error: reqwest::Error) -> KernelError {
    if error.is_timeout() {
        return KernelError::plugin("http_timeout", format!("request timed out: {error}"));
    }
    KernelError::plugin("http", error.to_string())
}

fn header_err(error: impl std::fmt::Display) -> KernelError {
    KernelError::plugin("http", error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_live_sse_deltas_generically() {
        use nacho_contracts::http::SseMatchClause;

        let simple = SseDeltaExtractor::Pointer {
            matches: Vec::new(),
            pointer: "/choices/0/delta/content".to_owned(),
        };
        let chunk = r#"data: {"choices":[{"delta":{"content":"Hello "}}]}"#;
        assert_eq!(simple.extract_line(chunk).as_deref(), Some("Hello "));
        assert_eq!(simple.extract_line("data: [DONE]"), None);

        let filtered = SseDeltaExtractor::Pointer {
            matches: vec![
                SseMatchClause {
                    pointer: "/type".to_owned(),
                    equals: "content_block_delta".to_owned(),
                },
                SseMatchClause {
                    pointer: "/delta/type".to_owned(),
                    equals: "text_delta".to_owned(),
                },
            ],
            pointer: "/delta/text".to_owned(),
        };
        let typed = r#"data: {"type":"content_block_delta","delta":{"type":"text_delta","text":"world"}}"#;
        assert_eq!(filtered.extract_line(typed).as_deref(), Some("world"));

        let parts = SseDeltaExtractor::ArrayConcat {
            array_pointer: "/candidates/0/content/parts".to_owned(),
            text_field: "text".to_owned(),
            skip_true_field: Some("thought".to_owned()),
        };
        let arr = r#"data: {"candidates":[{"content":{"parts":[{"thought":true,"text":"hmm"},{"text":"!"}]}}]}"#;
        assert_eq!(parts.extract_line(arr).as_deref(), Some("!"));
    }

    async fn spawn_redirect_pair() -> (u16, tokio::task::JoinHandle<()>, tokio::task::JoinHandle<()>) {
        use axum::Router;
        use axum::http::{HeaderMap, StatusCode, header};
        use axum::response::IntoResponse;
        use axum::routing::get;

        let target_app = Router::new().route(
            "/asset.wasm",
            get(|headers: HeaderMap| async move {
                let body = if headers.contains_key(header::AUTHORIZATION) {
                    "LEAKED"
                } else {
                    "SAFE_BINARY"
                };
                ([(header::CONTENT_TYPE, "application/octet-stream")], body)
            }),
        );
        let target_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind target");
        let target_port = target_listener.local_addr().expect("addr").port();
        let target_srv = tokio::spawn(async move {
            let _ = axum::serve(target_listener, target_app).await;
        });
        let redirect_url = format!("http://localhost:{target_port}/asset.wasm");
        let origin_app = Router::new().route(
            "/api/asset",
            get(move |headers: HeaderMap| {
                let loc = redirect_url.clone();
                async move {
                    if headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok())
                        != Some("Bearer secret-token")
                    {
                        return (StatusCode::UNAUTHORIZED, HeaderMap::new()).into_response();
                    }
                    let mut out = HeaderMap::new();
                    if let Ok(val) = header::HeaderValue::from_str(&loc) {
                        out.insert(header::LOCATION, val);
                    }
                    (StatusCode::FOUND, out).into_response()
                }
            }),
        );
        let origin_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind origin");
        let origin_port = origin_listener.local_addr().expect("addr").port();
        let origin_srv = tokio::spawn(async move {
            let _ = axum::serve(origin_listener, origin_app).await;
        });
        (origin_port, origin_srv, target_srv)
    }

    #[tokio::test]
    async fn strips_authorization_header_on_cross_origin_redirect() {
        let (origin_port, origin_srv, target_srv) = spawn_redirect_pair().await;
        let plugin = LocalHttpPlugin::new();
        let mut headers = BTreeMap::new();
        headers.insert("authorization".to_owned(), "Bearer secret-token".to_owned());
        headers.insert("accept".to_owned(), "application/octet-stream".to_owned());
        let req = HttpRequest {
            method: "GET".to_owned(),
            url: format!("http://127.0.0.1:{origin_port}/api/asset"),
            headers,
            body: None,
            timeout_ms: None,
        };
        let res: HttpResponse = plugin
            .request(Payload::json(&req).expect("req"))
            .await
            .expect("http")
            .parse_json()
            .expect("resp");
        assert_eq!(res.status, 200);
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(res.body.trim())
            .expect("b64");
        assert_eq!(decoded, b"SAFE_BINARY");
        origin_srv.abort();
        target_srv.abort();
    }

    #[tokio::test]
    async fn streaming_stop_reads_the_loop_cancel_key() {
        let kernel = nacho_kernel::Kernel::new();
        kernel
            .register_plugin(
                std::sync::Arc::new(crate::SqliteStoragePlugin::in_memory().expect("storage")),
                Payload::empty(),
            )
            .await
            .expect("mount storage");
        let plugin = std::sync::Arc::new(LocalHttpPlugin::new());
        kernel
            .register_plugin(plugin.clone(), Payload::empty())
            .await
            .expect("mount http");
        let ctx = plugin.context().expect("context");
        assert!(!is_cancelled(&ctx, "s1").await);
        let put = |namespace: &str, value: Value| KvPutReq {
            namespace: namespace.to_owned(),
            key: "s1".to_owned(),
            value,
        };
        let stale = put("loop_status", json!({ "cancel": true }));
        kernel
            .call_service(services::STORAGE, "kv_put", Payload::json(&stale).expect("stale"))
            .await
            .expect("put status");
        assert!(!is_cancelled(&ctx, "s1").await);
        let cancel = put("loop_cancel", Value::Bool(true));
        kernel
            .call_service(services::STORAGE, "kv_put", Payload::json(&cancel).expect("cancel"))
            .await
            .expect("put cancel");
        assert!(is_cancelled(&ctx, "s1").await);
    }

    #[test]
    fn extracts_human_friendly_proxy_status_details() {
        let mut status = ProxyStatusState::default();
        let mut apply = |line: &str| status.apply_line(line);
        assert_eq!(
            apply(r#"data: {"type":"tool_call","tool":"mcp__nacho__read_file"}"#).as_deref(),
            Some("Reading file...")
        );
        assert_eq!(
            apply(r#"data: {"type":"tool_call","tool":"mcp_nacho.read_file"}"#).as_deref(),
            Some("Reading file...")
        );
        assert_eq!(
            apply(r#"data: {"type":"tool_call","tool":"Reading Cargo.toml"}"#).as_deref(),
            Some("Reading Cargo.toml...")
        );
        assert_eq!(
            apply(r#"data: {"type":"tool_call","tool":"Searching for relevant tools..."}"#)
                .as_deref(),
            Some("Searching for relevant tools...")
        );
        assert_eq!(
            apply(r#"data: {"type":"tool_result","tool":"read_file"}"#).as_deref(),
            Some("Thinking...")
        );
        assert_eq!(
            apply(r#"data: {"type":"status","detail":"Starting..."}"#).as_deref(),
            Some("Starting...")
        );
    }

    #[test]
    fn proxy_receipt_uses_the_stream_session_and_survives_fragmented_frames() {
        let spec = StreamSpec {
            session_id: "actual",
            protocol: "acp-proxy",
            extractor: None,
            replay: None,
            passive: false,
        };
        let mut tracker = StreamTracker::new();
        let data = br#"data: {"type":"input_delivery","session_id":"other","turn_id":7,"id":"pending","delivered":true}

"#;
        for chunk in data.chunks(7) {
            tracker.push_chunk(chunk, &spec);
        }
        assert_eq!(tracker.pending_segments.len(), 1);
        assert_eq!(tracker.pending_segments[0].kind, "input_delivery");
        assert_eq!(
            tracker.pending_segments[0].payload,
            serde_json::json!({
                "session_id":"actual","turn_id":7,"id":"pending","delivered":true
            })
        );
    }

    #[test]
    fn proxy_commits_ordered_summary_blocks_without_raw_reasoning_or_draft_loss() {
        let extractor = SseDeltaExtractor::Pointer {
            matches: vec![nacho_contracts::http::SseMatchClause {
                pointer: "/type".into(),
                equals: "delta".into(),
            }],
            pointer: "/text".into(),
        };
        let spec = StreamSpec {
            session_id: "s",
            protocol: "acp-proxy",
            extractor: Some(&extractor),
            replay: None,
            passive: false,
        };
        let mut tracker = StreamTracker::new();
        let data = br#"data: {"type":"thinking","detail":"Look","kind":"summary"}
data: {"type":"thinking","detail":"Looking","kind":"summary"}
data: {"type":"thinking","detail":" here","kind":"summary"}
data: {"type":"thinking","detail":"hidden","kind":"raw"}
data: {"type":"tool_call","tool":"read_file"}
data: {"type":"tool_result"}
data: {"type":"thinking","detail":"Found it"}
data: {"type":"delta","text":"Checking"}
data: {"type":"thinking","detail":"Next","kind":"summary"}
data: {"type":"assistant_segment","text":"Checking"}
data: {"type":"thinking","detail":"Final check","kind":"summary"}
data: {"type":"delta","text":"Answer"}
data: {"type":"done"}
"#;
        for chunk in data.chunks(37) {
            tracker.push_chunk(chunk, &spec);
        }
        let segments: Vec<_> = tracker.pending_segments.iter().map(|req| {
            assert_eq!(req.session_id, "s");
            (req.kind.as_str(), req.payload["content"].as_str().unwrap())
        }).collect();
        assert_eq!(segments, [
            ("reasoning_summary", "Looking here"),
            ("reasoning_summary", "Found it"),
            ("assistant_message", "Checking"),
            ("reasoning_summary", "Next"),
            ("reasoning_summary", "Final check"),
        ]);
        assert_eq!(tracker.drafts["s"], "Answer");
    }

    #[test]
    fn streams_reasoning_summary_deltas_into_proxy_status() {
        let mut status = ProxyStatusState::default();
        assert_eq!(
            status
                .apply_line(r#"data: {"type":"thinking","detail":"Inspecting the","kind":"summary"}"#)
                .as_deref(),
            Some("Inspecting the")
        );
        assert_eq!(
            status
                .apply_line(r#"data: {"type":"thinking","detail":" parser","kind":"summary"}"#)
                .as_deref(),
            Some("Inspecting the parser")
        );
        assert_eq!(
            status.apply_line(
                r#"data: {"type":"thinking","detail":"Inspecting the parser","kind":"summary"}"#
            ),
            None
        );
        assert_eq!(
            status.apply_line(r#"data: {"type":"thinking","detail":"raw chain","kind":"raw"}"#),
            None
        );
        assert_eq!(
            status
                .apply_line(r#"data: {"type":"thinking","detail":"\n\nNext part"}"#)
                .as_deref(),
            Some("Next part")
        );
        assert_eq!(
            status
                .apply_line(r#"data: {"type":"tool_call","tool":"run_command"}"#)
                .as_deref(),
            Some("Running command...")
        );
        assert_eq!(
            status
                .apply_line(r#"data: {"type":"thinking","detail":"fresh thought","kind":"summary"}"#)
                .as_deref(),
            Some("fresh thought")
        );
    }

    #[test]
    fn shows_only_the_start_of_the_current_reasoning_paragraph() {
        let mut status = ProxyStatusState::default();
        let prefix = "First paragraph opening ";
        let expected = format!(
            "{prefix}{}…",
            "x".repeat(PROXY_REASONING_LABEL_CHARS - prefix.len())
        );
        let opening = format!("{prefix}{}", "x".repeat(150));
        let first = status.apply_line(&format!(
            r#"data: {{"type":"thinking","detail":{},"kind":"summary"}}"#,
            serde_json::Value::String(opening)
        ));
        assert_eq!(first.as_deref(), Some(expected.as_str()));
        let continued = status
            .apply_line(&format!(
                r#"data: {{"type":"thinking","detail":{},"kind":"summary"}}"#,
                serde_json::Value::String("y".repeat(150))
            ));
        assert_eq!(continued.as_deref(), Some(expected.as_str()));
        assert_eq!(
            status.apply_line(r#"data: {"type":"thinking","detail":"\n\n","kind":"summary"}"#),
            None
        );
        assert_eq!(
            status
                .apply_line(
                    r#"data: {"type":"thinking","detail":"Second paragraph starts here","kind":"summary"}"#
                )
                .as_deref(),
            Some("Second paragraph starts here")
        );
        assert_eq!(
            status
                .apply_line(
                    r#"data: {"type":"thinking","detail":" and continues","kind":"summary"}"#
                )
                .as_deref(),
            Some("Second paragraph starts here and continues")
        );
    }

    #[tokio::test]
    async fn enforces_per_request_timeout_ms() {
        use axum::Router;
        use axum::routing::get;

        let app = Router::new().route(
            "/slow",
            get(|| async {
                tokio::time::sleep(Duration::from_secs(5)).await;
                "ok"
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let plugin = LocalHttpPlugin::new();
        let req = HttpRequest {
            method: "GET".to_owned(),
            url: format!("http://127.0.0.1:{port}/slow"),
            headers: BTreeMap::new(),
            body: None,
            timeout_ms: Some(150),
        };
        let started = Instant::now();
        let err = plugin
            .request(Payload::json(&req).expect("req"))
            .await
            .expect_err("should time out");
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(
            err.to_string().to_ascii_lowercase().contains("timed out")
                || err.to_string().to_ascii_lowercase().contains("timeout"),
            "unexpected err: {err}"
        );
        srv.abort();
    }

    fn sample_multipart_request(port: u16, wasm_bytes: &[u8]) -> HttpMultipartRequest {
        HttpMultipartRequest {
            method: "PUT".to_owned(),
            url: format!("http://127.0.0.1:{port}/upload"),
            headers: BTreeMap::new(),
            parts: vec![
                HttpMultipartPart {
                    name: "metadata".to_owned(),
                    filename: None,
                    content_type: Some("application/json".to_owned()),
                    body: Some("{\"main_module\":\"entry.mjs\"}".to_owned()),
                    body_base64: None,
                },
                HttpMultipartPart {
                    name: "build/index_bg.wasm".to_owned(),
                    filename: Some("build/index_bg.wasm".to_owned()),
                    content_type: Some("application/wasm".to_owned()),
                    body: None,
                    body_base64: Some(base64::engine::general_purpose::STANDARD.encode(wasm_bytes)),
                },
            ],
            timeout_ms: Some(5_000),
        }
    }

    #[tokio::test]
    async fn sends_multipart_request_with_text_and_binary_parts() {
        use axum::Router;
        use axum::body::Bytes;
        use axum::http::HeaderMap;
        use axum::routing::put;
        use std::sync::{Arc, Mutex as StdMutex};

        let captured: Arc<StdMutex<(String, Vec<u8>)>> =
            Arc::new(StdMutex::new((String::new(), Vec::new())));
        let captured_clone = Arc::clone(&captured);
        let app = Router::new().route(
            "/upload",
            put(move |headers: HeaderMap, body: Bytes| {
                let cap = Arc::clone(&captured_clone);
                async move {
                    let ct = headers
                        .get("content-type")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_owned();
                    *cap.lock().expect("lock") = (ct, body.to_vec());
                    "{\"success\":true}"
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let wasm_bytes = [0x00_u8, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
        let req = sample_multipart_request(port, &wasm_bytes);
        let payload = LocalHttpPlugin::new()
            .request_multipart(Payload::json(&req).expect("req"))
            .await
            .expect("multipart");
        let res: HttpResponse = payload.parse_json().expect("parse");
        assert_eq!(res.status, 200);
        let (ct, body) = captured.lock().expect("lock").clone();
        assert!(ct.starts_with("multipart/form-data; boundary=----NachoMultipart"));
        assert!(body.windows(wasm_bytes.len()).any(|w| w == wasm_bytes));
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("name=\"metadata\""));
        assert!(text.contains("filename=\"build/index_bg.wasm\""));
        assert!(text.contains("Content-Type: application/wasm"));
        srv.abort();
    }
}
