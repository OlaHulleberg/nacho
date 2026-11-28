use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use base64::Engine as _;
use futures_util::StreamExt;
use nacho_contracts::http::{HttpRequest, HttpResponse, HttpStreamReq};
use nacho_contracts::session::AppendEventReq;
use nacho_contracts::storage::{KvDeleteReq, KvGetReq, KvGetRes, KvPutReq};
use nacho_contracts::{services, topics};
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use serde_json::{Value, json};

const PLUGIN_ID: &str = "nacho.host.http-local";
const FLUSH_INTERVAL: Duration = Duration::from_millis(45);
const CANCEL_CHECK_INTERVAL: Duration = Duration::from_millis(200);
const STREAM_NS: &str = "loop_stream";
const STATUS_NS: &str = "loop_status";

pub struct LocalHttpPlugin {
    client: reqwest::Client,
    ctx: Mutex<Option<Context>>,
}

impl LocalHttpPlugin {
    pub fn new() -> Self {
        Self {
            client: reqwest::Client::new(),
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
        let response = self
            .build_request(&request.method, &request.url, &request.headers, request.body)?
            .send()
            .await
            .map_err(http_err)?;
        let status = response.status().as_u16();
        let headers = collect_headers(response.headers());
        let body = if is_binary_content_type(&headers) {
            let bytes = response.bytes().await.map_err(http_err)?;
            base64::engine::general_purpose::STANDARD.encode(bytes)
        } else {
            response.text().await.map_err(http_err)?
        };
        Payload::json(&HttpResponse {
            status,
            headers,
            body,
        })
    }

    async fn request_stream(&self, input: Payload) -> Result<Payload, KernelError> {
        let req: HttpStreamReq = input.parse_json()?;
        let response = self
            .build_request(&req.method, &req.url, &req.headers, req.body)?
            .send()
            .await
            .map_err(http_err)?;
        let status = response.status().as_u16();
        let headers = collect_headers(response.headers());
        if !(200..300).contains(&status) {
            let body = response.text().await.map_err(http_err)?;
            return Payload::json(&HttpResponse {
                status,
                headers,
                body,
            });
        }
        let body = stream_body(
            response,
            self.context(),
            &req.session_id,
            &req.protocol,
        )
        .await?;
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
                "request_stream" => self.request_stream(input).await,
                other => Err(KernelError::plugin(
                    "unknown_method",
                    format!("unknown http method: {other}"),
                )),
            }
        })
    }
}

struct StreamTracker {
    raw_body: String,
    line_buf: String,
    draft_text: String,
    pending_delta: String,
    pending_events: Vec<(String, Value)>,
    last_flush: Instant,
    last_cancel_check: Instant,
}

impl StreamTracker {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            raw_body: String::new(),
            line_buf: String::new(),
            draft_text: String::new(),
            pending_delta: String::new(),
            pending_events: Vec::new(),
            last_flush: now.checked_sub(FLUSH_INTERVAL).unwrap_or(now),
            last_cancel_check: now,
        }
    }

    fn push_chunk(&mut self, text: &str, protocol: &str) {
        self.raw_body.push_str(text);
        self.line_buf.push_str(text);
        while let Some(pos) = self.line_buf.find('\n') {
            let line = self.line_buf[..pos].trim_end_matches('\r').to_owned();
            self.line_buf.drain(..=pos);
            if protocol == "nacho-turn"
                && let Some((kind, payload)) = extract_nacho_event(&line)
            {
                self.draft_text.clear();
                self.pending_delta.clear();
                self.pending_events.push((kind, payload));
                continue;
            }
            if let Some(delta) = extract_sse_delta(&line, protocol) {
                self.draft_text.push_str(&delta);
                self.pending_delta.push_str(&delta);
            }
        }
    }
}

async fn stream_body(
    response: reqwest::Response,
    ctx: Option<Context>,
    session_id: &str,
    protocol: &str,
) -> Result<String, KernelError> {
    let mut stream = response.bytes_stream();
    let mut tracker = StreamTracker::new();
    while let Some(next) = stream.next().await {
        let bytes = next.map_err(http_err)?;
        tracker.push_chunk(&String::from_utf8_lossy(&bytes), protocol);
        if let Some(ref ctx) = ctx
            && tick_stream(ctx, session_id, &mut tracker).await
        {
            break;
        }
    }
    if let Some(ref ctx) = ctx {
        flush_final(ctx, session_id, &mut tracker).await;
    }
    Ok(tracker.raw_body)
}

async fn tick_stream(ctx: &Context, session_id: &str, tracker: &mut StreamTracker) -> bool {
    if !tracker.pending_events.is_empty() {
        flush_events(ctx, session_id, tracker).await;
    }
    if !tracker.pending_delta.is_empty() && tracker.last_flush.elapsed() >= FLUSH_INTERVAL {
        flush_delta(ctx, session_id, tracker).await;
    }
    if tracker.last_cancel_check.elapsed() >= CANCEL_CHECK_INTERVAL {
        tracker.last_cancel_check = Instant::now();
        return is_cancelled(ctx, session_id).await;
    }
    false
}

async fn flush_final(ctx: &Context, session_id: &str, tracker: &mut StreamTracker) {
    if !tracker.pending_events.is_empty() {
        flush_events(ctx, session_id, tracker).await;
    }
    if !tracker.pending_delta.is_empty() {
        flush_delta(ctx, session_id, tracker).await;
    }
}

async fn flush_events(ctx: &Context, session_id: &str, tracker: &mut StreamTracker) {
    let events = std::mem::take(&mut tracker.pending_events);
    let del = KvDeleteReq {
        namespace: STREAM_NS.to_owned(),
        key: session_id.to_owned(),
    };
    if let Ok(payload) = Payload::json(&del) {
        let _ = ctx.call_service(services::STORAGE, "kv_delete", payload).await;
    }
    for (kind, payload) in events {
        let req = AppendEventReq {
            session_id: session_id.to_owned(),
            kind,
            payload,
        };
        if let Ok(body) = Payload::json(&req) {
            let _ = ctx.call_service(services::SESSION, "append_event", body).await;
        }
    }
    if let Ok(payload) = Payload::json(&json!({ "kind": "stream_event", "session_id": session_id })) {
        let _ = ctx.emit(topics::UI_UPDATED, payload).await;
    }
}

async fn flush_delta(ctx: &Context, session_id: &str, tracker: &mut StreamTracker) {
    let delta = std::mem::take(&mut tracker.pending_delta);
    tracker.last_flush = Instant::now();
    let put = KvPutReq {
        namespace: STREAM_NS.to_owned(),
        key: session_id.to_owned(),
        value: Value::String(tracker.draft_text.clone()),
    };
    if let Ok(payload) = Payload::json(&put) {
        let _ = ctx.call_service(services::STORAGE, "kv_put", payload).await;
    }
    let event = json!({
        "session_id": session_id,
        "delta": delta,
        "text": tracker.draft_text,
    });
    if let Ok(payload) = Payload::json(&event) {
        let _ = ctx.emit(topics::AGENT_DELTA, payload).await;
    }
    if let Ok(payload) = Payload::json(&json!({ "kind": "stream", "session_id": session_id })) {
        let _ = ctx.emit(topics::UI_UPDATED, payload).await;
    }
}

async fn is_cancelled(ctx: &Context, session_id: &str) -> bool {
    let req = KvGetReq {
        namespace: STATUS_NS.to_owned(),
        key: session_id.to_owned(),
    };
    let Ok(payload) = Payload::json(&req) else {
        return false;
    };
    let Ok(out) = ctx.call_service(services::STORAGE, "kv_get", payload).await else {
        return false;
    };
    out.parse_json::<KvGetRes>()
        .ok()
        .and_then(|res| res.value)
        .and_then(|val| val.get("cancel").and_then(Value::as_bool))
        .unwrap_or(false)
}

pub fn extract_sse_delta(line: &str, protocol: &str) -> Option<String> {
    let data = line.trim().strip_prefix("data:")?.trim();
    if data.is_empty() || data == "[DONE]" {
        return None;
    }
    let value: Value = serde_json::from_str(data).ok()?;
    match protocol {
        "anthropic" => anthropic_delta(&value),
        "gemini" => gemini_delta(&value),
        "nacho-turn" => nacho_turn_delta(&value),
        _ => openai_delta(&value),
    }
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

fn extract_nacho_event(line: &str) -> Option<(String, Value)> {
    let data = line.trim().strip_prefix("data:")?.trim();
    let value: Value = serde_json::from_str(data).ok()?;
    if value.get("type").and_then(Value::as_str) != Some("event") {
        return None;
    }
    let event = value.get("event")?;
    let kind = event.get("kind").and_then(Value::as_str)?;
    if kind == "user_message" {
        return None;
    }
    let payload = event.get("payload").cloned().unwrap_or(Value::Null);
    Some((kind.to_owned(), payload))
}

fn openai_delta(value: &Value) -> Option<String> {
    value
        .pointer("/choices/0/delta/content")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn anthropic_delta(value: &Value) -> Option<String> {
    if value.get("type").and_then(Value::as_str) != Some("content_block_delta") {
        return None;
    }
    if value.pointer("/delta/type").and_then(Value::as_str) != Some("text_delta") {
        return None;
    }
    value
        .pointer("/delta/text")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn gemini_delta(value: &Value) -> Option<String> {
    let parts = value
        .pointer("/candidates/0/content/parts")
        .and_then(Value::as_array)?;
    let text: String = parts
        .iter()
        .filter_map(|part| part.get("text").and_then(Value::as_str))
        .collect();
    if text.is_empty() { None } else { Some(text) }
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

fn http_err(error: reqwest::Error) -> KernelError {
    KernelError::plugin("http", error.to_string())
}

fn header_err(error: impl std::fmt::Display) -> KernelError {
    KernelError::plugin("http", error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_live_sse_deltas_for_all_protocols() {
        let oa = r#"data: {"choices":[{"delta":{"content":"Hello "}}]}"#;
        assert_eq!(
            extract_sse_delta(oa, "openai-compatible").as_deref(),
            Some("Hello ")
        );
        let ant = r#"data: {"type":"content_block_delta","delta":{"type":"text_delta","text":"world"}}"#;
        assert_eq!(extract_sse_delta(ant, "anthropic").as_deref(), Some("world"));
        let gem = r#"data: {"candidates":[{"content":{"parts":[{"text":"!"}]}}]}"#;
        assert_eq!(extract_sse_delta(gem, "gemini").as_deref(), Some("!"));
        assert_eq!(extract_sse_delta("data: [DONE]", "openai-compatible"), None);
    }
}
