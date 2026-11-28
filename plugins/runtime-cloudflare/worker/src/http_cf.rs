use std::collections::BTreeMap;
use std::sync::Mutex;

use futures_util::StreamExt;
use nacho_contracts::{http, services, topics};
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use serde_json::{Value, json};
use worker::{Fetch, Headers, Method, Request, RequestInit};

const PLUGIN_ID: &str = "nacho.cf.http";
const VERSION: &str = "0.1.0";

#[derive(Default)]
pub struct CfHttpPlugin {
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

fn extract_sse_delta(line: &str, protocol: &str) -> Option<String> {
    let data = line.trim().strip_prefix("data:")?.trim();
    if data.is_empty() || data == "[DONE]" {
        return None;
    }
    let value: Value = serde_json::from_str(data).ok()?;
    match protocol {
        "anthropic" => anthropic_delta(&value),
        "gemini" => gemini_delta(&value),
        _ => openai_delta(&value),
    }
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

impl CfHttpPlugin {
    fn context(&self) -> Option<Context> {
        self.ctx
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    async fn fetch_raw(
        &self,
        method: &str,
        url: &str,
        headers: &BTreeMap<String, String>,
        body: Option<String>,
    ) -> Result<worker::Response, KernelError> {
        let mut init = RequestInit::new();
        init.with_method(parse_method(method)?);
        init.with_headers(build_headers(headers)?);
        if let Some(body) = body {
            init.with_body(Some(body.into()));
        }
        let request = Request::new_with_init(url, &init).map_err(request_failure)?;
        Fetch::Request(request).send().await.map_err(request_failure)
    }

    async fn request(&self, req: http::HttpRequest) -> Result<http::HttpResponse, KernelError> {
        let mut response = self
            .fetch_raw(&req.method, &req.url, &req.headers, req.body)
            .await?;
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
    }

    async fn request_stream(
        &self,
        req: http::HttpStreamReq,
    ) -> Result<http::HttpResponse, KernelError> {
        let mut response = self
            .fetch_raw(&req.method, &req.url, &req.headers, req.body)
            .await?;
        let status = response.status_code();
        let headers = collect_headers(response.headers());
        if !(200..300).contains(&status) {
            let body = response.text().await.map_err(request_failure)?;
            return Ok(http::HttpResponse {
                status,
                headers,
                body,
            });
        }
        let body = read_sse_stream(
            &mut response,
            self.context(),
            &req.session_id,
            &req.protocol,
        )
        .await?;
        Ok(http::HttpResponse {
            status,
            headers,
            body,
        })
    }
}

async fn read_sse_stream(
    response: &mut worker::Response,
    ctx: Option<Context>,
    session_id: &str,
    protocol: &str,
) -> Result<String, KernelError> {
    let Ok(mut stream) = response.stream() else {
        return response.text().await.map_err(request_failure);
    };
    let mut raw_body = String::new();
    let mut line_buf = String::new();
    while let Some(chunk) = stream.next().await {
        let bytes = chunk.map_err(request_failure)?;
        let text = String::from_utf8_lossy(&bytes);
        raw_body.push_str(&text);
        line_buf.push_str(&text);
        while let Some(pos) = line_buf.find('\n') {
            let line = line_buf[..pos].trim_end_matches('\r').to_owned();
            line_buf.drain(..=pos);
            if let Some(delta) = extract_sse_delta(&line, protocol)
                && let Some(ref ctx) = ctx
            {
                let event = json!({ "session_id": session_id, "delta": delta });
                if let Ok(payload) = Payload::json(&event) {
                    let _ = ctx.emit(topics::AGENT_DELTA, payload).await;
                }
            }
        }
    }
    Ok(raw_body)
}

async fn dispatch(
    plugin: &CfHttpPlugin,
    method: &str,
    input: Payload,
) -> Result<Payload, KernelError> {
    match method {
        "request" => Payload::json(&plugin.request(input.parse_json()?).await?),
        "request_stream" => Payload::json(&plugin.request_stream(input.parse_json()?).await?),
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
        _service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(dispatch(self, method, input))
    }
}
