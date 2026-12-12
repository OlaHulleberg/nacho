use std::collections::BTreeMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::alarm::Owner;

use futures_util::future::{Either, select};
use futures_util::{StreamExt, pin_mut};
use nacho_contracts::storage::KvPutReq;
use nacho_contracts::{http, services, topics};
use nacho_kernel::{BoxFuture, Caller, Context, KernelError, Manifest, Payload, PluginInstance};
use serde_json::{Value, json};
use worker::{AbortController, Delay, Fetch, Headers, Method, Request, RequestInit};

const PLUGIN_ID: &str = "nacho.cf.http";
const VERSION: &str = "0.1.0";
const LOOP_STATUS_NS: &str = "loop_status";
const ACP_STREAM_HEADER_TIMEOUT_MS: u64 = 20_000;
const GENERIC_STREAM_HEADER_TIMEOUT_MS: u64 = 45_000;
const ACP_STREAM_IDLE_TIMEOUT_MS: u64 = 90_000;
const GENERIC_STREAM_IDLE_TIMEOUT_MS: u64 = 180_000;

pub struct CfHttpPlugin {
    owner: Arc<Owner>,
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
        Self { owner, ctx: Mutex::default() }
    }

    fn context(&self) -> Option<Context> {
        self.ctx
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    async fn fetch_raw(
        req: &RawFetchSpec<'_>,
        signal: Option<&worker::AbortSignal>,
    ) -> Result<worker::Response, KernelError> {
        let mut init = RequestInit::new();
        init.with_method(parse_method(req.method)?);
        init.with_headers(build_headers(req.headers)?);
        if let Some(body) = req.body {
            init.with_body(Some(body.into()));
        }
        let request = Request::new_with_init(req.url, &init).map_err(request_failure)?;
        let fetch = Fetch::Request(request);
        match signal {
            Some(sig) => fetch.send_with_signal(sig).await.map_err(request_failure),
            None => fetch.send().await.map_err(request_failure),
        }
    }

    pub(crate) async fn request(req: http::HttpRequest) -> Result<http::HttpResponse, KernelError> {
        let timeout_ms = req.timeout_ms.filter(|&ms| ms > 0);
        let controller = timeout_ms.map(|_| AbortController::default());
        let signal = controller.as_ref().map(AbortController::signal);
        let url = req.url.clone();
        let spec = RawFetchSpec {
            method: &req.method,
            url: &req.url,
            headers: &req.headers,
            body: req.body.as_deref(),
        };
        let work = async {
            let mut response = Self::fetch_raw(&spec, signal.as_ref()).await?;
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
        race_timeout(work, timeout_ms, controller, &url).await
    }

    async fn request_stream(
        &self,
        req: http::HttpStreamReq,
    ) -> Result<http::HttpResponse, KernelError> {
        let header_ms = stream_header_timeout_ms(&req.protocol);
        let controller = AbortController::default();
        let signal = controller.signal();
        let spec = RawFetchSpec {
            method: &req.method,
            url: &req.url,
            headers: &req.headers,
            body: req.body.as_deref(),
        };
        let mut response =
            match race_timeout_ref(Self::fetch_raw(&spec, Some(&signal)), header_ms, &req.url).await
            {
                Ok(resp) => resp,
                Err(err) => {
                    controller.abort();
                    return Err(err);
                }
            };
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
        let line_spec = SseLineSpec {
            session_id: &req.session_id,
            protocol: &req.protocol,
            extractor: req.delta_extractor.as_ref(),
        };
        let body = read_sse_stream(&mut response, self.context(), &line_spec, controller).await?;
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

async fn race_timeout<F, T>(
    fut: F,
    timeout_ms: Option<u64>,
    controller: Option<AbortController>,
    url: &str,
) -> Result<T, KernelError>
where
    F: Future<Output = Result<T, KernelError>>,
{
    let Some(ms) = timeout_ms else {
        return fut.await;
    };
    let delay = Delay::from(Duration::from_millis(ms));
    pin_mut!(fut);
    pin_mut!(delay);
    match select(fut, delay).await {
        Either::Left((res, _)) => res,
        Either::Right((_, _)) => {
            if let Some(ctrl) = controller {
                ctrl.abort();
            }
            Err(KernelError::plugin(
                "http_timeout",
                format!("request timed out after {ms}ms: {url}"),
            ))
        }
    }
}

async fn race_timeout_ref<F, T>(fut: F, ms: u64, url: &str) -> Result<T, KernelError>
where
    F: Future<Output = Result<T, KernelError>>,
{
    let delay = Delay::from(Duration::from_millis(ms));
    pin_mut!(fut);
    pin_mut!(delay);
    match select(fut, delay).await {
        Either::Left((res, _)) => res,
        Either::Right((_, _)) => Err(KernelError::plugin(
            "http_timeout",
            format!("request timed out after {ms}ms: {url}"),
        )),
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
    controller: AbortController,
) -> Result<String, KernelError> {
    let Ok(mut stream) = response.stream() else {
        return response.text().await.map_err(request_failure);
    };
    let idle_ms = stream_idle_timeout_ms(spec.protocol);
    let mut raw_body = String::new();
    let mut line_buf = String::new();
    let mut last_status = String::new();
    loop {
        let next_chunk = next_stream_chunk(&mut stream, idle_ms).await;
        let Some(chunk) = (match next_chunk {
            Ok(item) => item,
            Err(err) => {
                controller.abort();
                return Err(err);
            }
        }) else {
            break;
        };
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

async fn next_stream_chunk<S>(
    stream: &mut S,
    idle_ms: u64,
) -> Result<Option<Result<Vec<u8>, worker::Error>>, KernelError>
where
    S: futures_util::Stream<Item = Result<Vec<u8>, worker::Error>> + Unpin,
{
    let next_fut = stream.next();
    let delay = Delay::from(Duration::from_millis(idle_ms));
    pin_mut!(next_fut);
    pin_mut!(delay);
    match select(next_fut, delay).await {
        Either::Left((item, _)) => Ok(item),
        Either::Right((_, _)) => Err(KernelError::plugin(
            "http_timeout",
            format!("SSE stream stalled after {}s without data", idle_ms / 1000),
        )),
    }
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
    caller: &Caller,
    method: &str,
    input: Payload,
) -> Result<Payload, KernelError> {
    match method {
        "request" => {
            let req: http::HttpRequest = input.parse_json()?;
            let plan = plugin.owner.plan(caller, &req.method, &req.url, req.timeout_ms)?;
            Payload::json(&plugin.owner.run(plan, CfHttpPlugin::request(req)).await?)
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
