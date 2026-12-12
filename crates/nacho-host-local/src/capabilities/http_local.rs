use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use base64::Engine as _;
use futures_util::StreamExt;
use nacho_contracts::http::{
    HttpMultipartPart, HttpMultipartRequest, HttpRequest, HttpResponse, HttpStreamReq,
    SseDeltaExtractor,
};
use nacho_contracts::session::AppendEventReq;
use nacho_contracts::storage::{
    KvDeleteReq, KvGetReq, KvGetRes, KvPutReq, LogAppendReq, LogReadReq, LogReadRes,
};
use nacho_contracts::{services, topics};
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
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
}

impl LocalHttpPlugin {
    pub fn new() -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(DEFAULT_CONNECT_TIMEOUT)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            client,
            ctx: Mutex::new(None),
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
        let mut builder =
            self.build_request(&request.method, &request.url, &request.headers, request.body)?;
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
        let mut builder = self.build_request(&request.method, &request.url, &headers, None)?;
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
        let req: HttpStreamReq = input.parse_json()?;
        let header_timeout = stream_header_timeout(&req.protocol);
        let send_fut = self
            .build_request(&req.method, &req.url, &req.headers, req.body)?
            .send();
        let response = tokio::time::timeout(header_timeout, send_fut)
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
            })?;
        let status = response.status().as_u16();
        if status >= 500 {
            log_http_server_error(&req.method, &req.url, status);
        }
        let headers = collect_headers(response.headers());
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
        };
        let body = stream_body(response, self.context(), &spec).await?;
        Payload::json(&HttpResponse {
            status,
            headers,
            body,
        })
    }

    fn build_request(
        &self,
        method: &str,
        url: &str,
        headers: &BTreeMap<String, String>,
        body: Option<String>,
    ) -> Result<reqwest::RequestBuilder, KernelError> {
        let method = reqwest::Method::from_bytes(method.as_bytes()).map_err(header_err)?;
        let mut builder = self.client.request(method, url);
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

    fn invoke_service<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            if service != services::HTTP {
                return Err(KernelError::ServiceNotFound(service.to_owned()));
            }
            match method {
                "request" => self.request(input).await,
                "request_multipart" => self.request_multipart(input).await,
                "request_stream" => self.request_stream(input).await,
                other => Err(KernelError::plugin(
                    "unknown_method",
                    format!("unknown http method: {other}"),
                )),
            }
        })
    }
}

enum SyncOp {
    KvPut {
        namespace: String,
        key: String,
        value: Value,
    },
    KvDelete {
        namespace: String,
        key: String,
    },
    LogAppend {
        stream: String,
        seq: u64,
        data: Value,
    },
}

struct StreamSpec<'a> {
    session_id: &'a str,
    protocol: &'a str,
    extractor: Option<&'a SseDeltaExtractor>,
}

struct StreamTracker {
    raw_body: String,
    line_buf: String,
    drafts: BTreeMap<String, String>,
    pending_deltas: BTreeMap<String, String>,
    exec_drafts: BTreeMap<String, (String, Option<String>)>,
    pending_exec: BTreeMap<String, (String, String, Option<String>)>,
    pending_events: Vec<(String, String, Value)>,
    pending_sync: Vec<SyncOp>,
    last_proxy_status: String,
    last_flush: Instant,
    last_cancel_check: Instant,
}

impl StreamTracker {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            raw_body: String::new(),
            line_buf: String::new(),
            drafts: BTreeMap::new(),
            pending_deltas: BTreeMap::new(),
            exec_drafts: BTreeMap::new(),
            pending_exec: BTreeMap::new(),
            pending_events: Vec::new(),
            pending_sync: Vec::new(),
            last_proxy_status: String::new(),
            last_flush: now.checked_sub(FLUSH_INTERVAL).unwrap_or(now),
            last_cancel_check: now,
        }
    }

    fn push_chunk(&mut self, text: &str, spec: &StreamSpec<'_>) {
        self.raw_body.push_str(text);
        self.line_buf.push_str(text);
        while let Some(pos) = self.line_buf.find('\n') {
            let line = self.line_buf[..pos].trim_end_matches('\r').to_owned();
            self.line_buf.drain(..=pos);
            self.handle_line(&line, spec);
        }
    }

    fn handle_line(&mut self, line: &str, spec: &StreamSpec<'_>) {
        if spec.protocol == "nacho-turn" {
            self.handle_nacho_line(line, spec.session_id);
            return;
        }
        if let Some(delta) = spec.extractor.and_then(|ext| ext.extract_line(line)) {
            self.drafts
                .entry(spec.session_id.to_owned())
                .or_default()
                .push_str(&delta);
            self.pending_deltas
                .entry(spec.session_id.to_owned())
                .or_default()
                .push_str(&delta);
            return;
        }
        if spec.protocol == "acp-proxy"
            && let Some(detail) = extract_proxy_status_detail(line)
            && self.last_proxy_status != detail
        {
            self.last_proxy_status = detail.clone();
            self.pending_sync.push(SyncOp::KvPut {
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

    fn handle_nacho_line(&mut self, line: &str, default_session: &str) {
        if let Some(op) = extract_nacho_sync(line) {
            self.pending_sync.push(op);
        } else if let Some((sid, stream, chunk, backend)) =
            extract_nacho_exec_output(line, default_session)
        {
            let entry = self
                .exec_drafts
                .entry(sid.clone())
                .or_insert_with(|| (String::new(), None));
            entry.0.push_str(&chunk);
            trim_head(&mut entry.0, MAX_EXEC_STREAM_BYTES);
            if backend.is_some() {
                entry.1 = backend.clone();
            }
            let pending = self
                .pending_exec
                .entry(sid)
                .or_insert_with(|| (stream, String::new(), backend.clone()));
            pending.1.push_str(&chunk);
            if backend.is_some() {
                pending.2 = backend;
            }
        } else if let Some((sid, kind, payload)) = extract_nacho_event(line, default_session) {
            self.drafts.remove(&sid);
            self.pending_deltas.remove(&sid);
            if kind == "tool_result" || kind == "tool_call" {
                self.exec_drafts.remove(&sid);
                self.pending_exec.remove(&sid);
            }
            self.pending_events.push((sid, kind, payload));
        } else if let Some((sid, delta)) = extract_nacho_delta(line, default_session) {
            self.drafts.entry(sid.clone()).or_default().push_str(&delta);
            self.pending_deltas.entry(sid).or_default().push_str(&delta);
        }
    }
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

fn extract_proxy_status_detail(line: &str) -> Option<String> {
    let data = line.trim().strip_prefix("data:")?.trim();
    let val: Value = serde_json::from_str(data).ok()?;
    match val.get("type").and_then(Value::as_str)? {
        "status" => val
            .get("detail")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        "thinking" => Some("Thinking...".to_owned()),
        "tool_call" => {
            let tool = val
                .get("tool")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("tool");
            Some(format_proxy_tool_status(tool))
        }
        "tool_result" => Some("Thinking...".to_owned()),
        _ => None,
    }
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
) -> Result<String, KernelError> {
    let mut stream = response.bytes_stream();
    let mut tracker = StreamTracker::new();
    let idle_timeout = stream_idle_timeout(spec.protocol);
    let mut last_activity = Instant::now();
    loop {
        match next_stream_step(
            &mut stream,
            ctx.as_ref(),
            spec.session_id,
            idle_timeout,
            last_activity,
        )
        .await
        {
            StreamStep::Chunk(next) => {
                let bytes = next.map_err(http_err)?;
                last_activity = Instant::now();
                tracker.push_chunk(&String::from_utf8_lossy(&bytes), spec);
                if let Some(ref ctx) = ctx
                    && tick_stream(ctx, spec.session_id, &mut tracker).await
                {
                    break;
                }
            }
            StreamStep::Eof | StreamStep::Cancelled => break,
            StreamStep::TimedOut => {
                if let Some(ref ctx) = ctx {
                    flush_final(ctx, &mut tracker).await;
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
        flush_final(ctx, &mut tracker).await;
    }
    Ok(tracker.raw_body)
}

async fn tick_stream(ctx: &Context, session_id: &str, tracker: &mut StreamTracker) -> bool {
    if !tracker.pending_sync.is_empty() {
        flush_sync(ctx, tracker).await;
    }
    if !tracker.pending_events.is_empty() {
        flush_events(ctx, tracker).await;
    }
    if (!tracker.pending_deltas.is_empty() || !tracker.pending_exec.is_empty())
        && tracker.last_flush.elapsed() >= FLUSH_INTERVAL
    {
        flush_deltas(ctx, tracker).await;
        flush_exec_output(ctx, tracker).await;
    }
    if tracker.last_cancel_check.elapsed() >= CANCEL_CHECK_INTERVAL {
        tracker.last_cancel_check = Instant::now();
        return is_cancelled(ctx, session_id).await;
    }
    false
}

async fn flush_final(ctx: &Context, tracker: &mut StreamTracker) {
    if !tracker.pending_sync.is_empty() {
        flush_sync(ctx, tracker).await;
    }
    if !tracker.pending_events.is_empty() {
        flush_events(ctx, tracker).await;
    }
    if !tracker.pending_deltas.is_empty() {
        flush_deltas(ctx, tracker).await;
    }
    if !tracker.pending_exec.is_empty() {
        flush_exec_output(ctx, tracker).await;
    }
}

async fn flush_sync(ctx: &Context, tracker: &mut StreamTracker) {
    let ops = std::mem::take(&mut tracker.pending_sync);
    for op in ops {
        apply_sync_op(ctx, op).await;
    }
    if let Ok(payload) = Payload::json(&json!({ "kind": "remote_sync" })) {
        let _ = ctx.emit(topics::UI_UPDATED, payload).await;
    }
}

async fn apply_sync_op(ctx: &Context, op: SyncOp) {
    match op {
        SyncOp::KvPut {
            namespace,
            key,
            value,
        } => {
            let req = KvPutReq {
                namespace,
                key,
                value,
            };
            if let Ok(payload) = Payload::json(&req) {
                let _ = ctx.call_service(services::STORAGE, "kv_put", payload).await;
            }
        }
        SyncOp::KvDelete { namespace, key } => {
            let req = KvDeleteReq { namespace, key };
            if let Ok(payload) = Payload::json(&req) {
                let _ = ctx.call_service(services::STORAGE, "kv_delete", payload).await;
            }
        }
        SyncOp::LogAppend { stream, seq, data } => {
            let read_req = LogReadReq {
                stream: stream.clone(),
                after_seq: seq.saturating_sub(1),
                limit: Some(1),
            };
            let exists = match Payload::json(&read_req) {
                Ok(p) => ctx
                    .call_service(services::STORAGE, "log_read", p)
                    .await
                    .ok()
                    .and_then(|out| out.parse_json::<LogReadRes>().ok())
                    .is_some_and(|res| !res.entries.is_empty()),
                Err(_) => false,
            };
            if !exists {
                let req = LogAppendReq { stream, data };
                if let Ok(payload) = Payload::json(&req) {
                    let _ = ctx.call_service(services::STORAGE, "log_append", payload).await;
                }
            }
        }
    }
}

async fn flush_events(ctx: &Context, tracker: &mut StreamTracker) {
    let events = std::mem::take(&mut tracker.pending_events);
    let mut last_sid = String::new();
    for (sid, kind, payload) in events {
        let del = KvDeleteReq {
            namespace: STREAM_NS.to_owned(),
            key: sid.clone(),
        };
        if let Ok(body) = Payload::json(&del) {
            let _ = ctx.call_service(services::STORAGE, "kv_delete", body).await;
        }
        if kind == "tool_result" || kind == "tool_call" {
            let clear_exec = KvDeleteReq {
                namespace: EXEC_STREAM_NS.to_owned(),
                key: sid.clone(),
            };
            if let Ok(body) = Payload::json(&clear_exec) {
                let _ = ctx.call_service(services::STORAGE, "kv_delete", body).await;
            }
        }
        let req = AppendEventReq {
            session_id: sid.clone(),
            kind,
            payload,
        };
        if let Ok(body) = Payload::json(&req) {
            let _ = ctx.call_service(services::SESSION, "append_event", body).await;
        }
        last_sid = sid;
    }
    if let Ok(payload) = Payload::json(&json!({ "kind": "stream_event", "session_id": last_sid })) {
        let _ = ctx.emit(topics::UI_UPDATED, payload).await;
    }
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
        if let Ok(payload) = Payload::json(&put) {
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

async fn flush_exec_output(ctx: &Context, tracker: &mut StreamTracker) {
    let pending = std::mem::take(&mut tracker.pending_exec);
    tracker.last_flush = Instant::now();
    for (sid, (stream, chunk, backend)) in pending {
        let (text, stored_backend) = tracker
            .exec_drafts
            .get(&sid)
            .cloned()
            .unwrap_or_else(|| (chunk.clone(), backend.clone()));
        let put = KvPutReq {
            namespace: EXEC_STREAM_NS.to_owned(),
            key: sid.clone(),
            value: json!({
                "text": text,
                "backend": stored_backend,
            }),
        };
        if let Ok(payload) = Payload::json(&put) {
            let _ = ctx.call_service(services::STORAGE, "kv_put", payload).await;
        }
        let event = json!({
            "session_id": &sid,
            "stream": stream,
            "chunk": chunk,
            "backend": backend,
        });
        if let Ok(payload) = Payload::json(&event) {
            let _ = ctx.emit(topics::EXEC_OUTPUT, payload).await;
        }
        if let Ok(payload) = Payload::json(&json!({ "kind": "exec_stream", "session_id": &sid })) {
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

fn nacho_turn_delta(value: &Value) -> Option<String> {
    if value.get("type").and_then(Value::as_str) != Some("delta") {
        return None;
    }
    value
        .get("delta")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn extract_nacho_delta(line: &str, default_session: &str) -> Option<(String, String)> {
    let data = line.trim().strip_prefix("data:")?.trim();
    let value: Value = serde_json::from_str(data).ok()?;
    let delta = nacho_turn_delta(&value)?;
    let sid = value
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_session)
        .to_owned();
    Some((sid, delta))
}

fn extract_nacho_event(line: &str, default_session: &str) -> Option<(String, String, Value)> {
    let data = line.trim().strip_prefix("data:")?.trim();
    let value: Value = serde_json::from_str(data).ok()?;
    if value.get("type").and_then(Value::as_str) != Some("event") {
        return None;
    }
    let event = value.get("event")?;
    let kind = event.get("kind").and_then(Value::as_str)?;
    let sid = event
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_session);
    if kind == "user_message" && sid == default_session {
        return None;
    }
    let payload = event.get("payload").cloned().unwrap_or(Value::Null);
    Some((sid.to_owned(), kind.to_owned(), payload))
}

fn extract_nacho_exec_output(
    line: &str,
    default_session: &str,
) -> Option<(String, String, String, Option<String>)> {
    let data = line.trim().strip_prefix("data:")?.trim();
    let value: Value = serde_json::from_str(data).ok()?;
    if value.get("type").and_then(Value::as_str) != Some("exec_output") {
        return None;
    }
    let chunk = value.get("chunk").and_then(Value::as_str)?.to_owned();
    if chunk.is_empty() {
        return None;
    }
    let sid = value
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_session)
        .to_owned();
    let stream = value
        .get("stream")
        .and_then(Value::as_str)
        .unwrap_or("stdout")
        .to_owned();
    let backend = value
        .get("backend")
        .and_then(Value::as_str)
        .map(str::to_owned);
    Some((sid, stream, chunk, backend))
}

fn extract_nacho_sync(line: &str) -> Option<SyncOp> {
    let data = line.trim().strip_prefix("data:")?.trim();
    let value: Value = serde_json::from_str(data).ok()?;
    match value.get("type").and_then(Value::as_str)? {
        "kv_put" => Some(SyncOp::KvPut {
            namespace: value.get("namespace")?.as_str()?.to_owned(),
            key: value.get("key")?.as_str()?.to_owned(),
            value: value.get("value").cloned().unwrap_or(Value::Null),
        }),
        "kv_delete" => Some(SyncOp::KvDelete {
            namespace: value.get("namespace")?.as_str()?.to_owned(),
            key: value.get("key")?.as_str()?.to_owned(),
        }),
        "log_append" => Some(SyncOp::LogAppend {
            stream: value.get("stream")?.as_str()?.to_owned(),
            seq: value.get("seq")?.as_u64()?,
            data: value.get("data").cloned().unwrap_or(Value::Null),
        }),
        _ => None,
    }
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
        assert_eq!(
            extract_proxy_status_detail(
                r#"data: {"type":"tool_call","tool":"mcp__nacho__read_file"}"#
            )
            .as_deref(),
            Some("Reading file...")
        );
        assert_eq!(
            extract_proxy_status_detail(
                r#"data: {"type":"tool_call","tool":"mcp_nacho.read_file"}"#
            )
            .as_deref(),
            Some("Reading file...")
        );
        assert_eq!(
            extract_proxy_status_detail(
                r#"data: {"type":"tool_call","tool":"Reading Cargo.toml"}"#
            )
            .as_deref(),
            Some("Reading Cargo.toml...")
        );
        assert_eq!(
            extract_proxy_status_detail(
                r#"data: {"type":"tool_call","tool":"Searching for relevant tools..."}"#
            )
            .as_deref(),
            Some("Searching for relevant tools...")
        );
        assert_eq!(
            extract_proxy_status_detail(r#"data: {"type":"tool_result","tool":"read_file"}"#)
                .as_deref(),
            Some("Thinking...")
        );
        assert_eq!(
            extract_proxy_status_detail(r#"data: {"type":"status","detail":"Starting..."}"#)
                .as_deref(),
            Some("Starting...")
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
