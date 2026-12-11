use std::collections::BTreeMap;
use std::sync::Mutex;

use futures_util::StreamExt;
use nacho_contracts::storage::KvPutReq;
use nacho_contracts::{http, services, topics};
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use serde_json::{Value, json};
use worker::{Fetch, Headers, Method, Request, RequestInit};

const PLUGIN_ID: &str = "nacho.cf.http";
const VERSION: &str = "0.1.0";
const LOOP_STATUS_NS: &str = "loop_status";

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
        let spec = SseLineSpec {
            session_id: &req.session_id,
            protocol: &req.protocol,
            extractor: req.delta_extractor.as_ref(),
        };
        let body = read_sse_stream(&mut response, self.context(), &spec).await?;
        Ok(http::HttpResponse {
            status,
            headers,
            body,
        })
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
        return response.text().await.map_err(request_failure);
    };
    let mut raw_body = String::new();
    let mut line_buf = String::new();
    let mut last_status = String::new();
    while let Some(chunk) = stream.next().await {
        let bytes = chunk.map_err(request_failure)?;
        let text = String::from_utf8_lossy(&bytes);
        raw_body.push_str(&text);
        line_buf.push_str(&text);
        while let Some(pos) = line_buf.find('\n') {
            let line = line_buf[..pos].trim_end_matches('\r').to_owned();
            line_buf.drain(..=pos);
            if let Some(ref ctx) = ctx {
                process_sse_line(ctx, spec, &line, &mut last_status).await;
            }
        }
    }
    Ok(raw_body)
}

async fn process_sse_line(
    ctx: &Context,
    spec: &SseLineSpec<'_>,
    line: &str,
    last_status: &mut String,
) {
    if let Some(delta) = spec.extractor.and_then(|ext| ext.extract_line(line)) {
        let event = json!({ "session_id": spec.session_id, "delta": delta });
        if let Ok(payload) = Payload::json(&event) {
            let _ = ctx.emit(topics::AGENT_DELTA, payload).await;
        }
        return;
    }
    if spec.protocol != "acp-proxy" {
        return;
    }
    let Some(detail) = extract_proxy_status_detail(line) else {
        return;
    };
    if *last_status == detail {
        return;
    }
    *last_status = detail.clone();
    let req = KvPutReq {
        namespace: LOOP_STATUS_NS.to_owned(),
        key: spec.session_id.to_owned(),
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
