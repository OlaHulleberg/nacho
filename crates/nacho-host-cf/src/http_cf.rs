use std::collections::BTreeMap;

use nacho_contracts::{http, services};
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use worker::{Fetch, Headers, Method, Request, RequestInit};

const PLUGIN_ID: &str = "nacho.cf.http";
const VERSION: &str = "0.1.0";

#[derive(Default)]
pub struct CfHttpPlugin;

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
    async fn request(&self, req: http::HttpRequest) -> Result<http::HttpResponse, KernelError> {
        let mut init = RequestInit::new();
        init.with_method(parse_method(&req.method)?);
        init.with_headers(build_headers(&req.headers)?);
        if let Some(body) = req.body {
            init.with_body(Some(body.into()));
        }
        let request = Request::new_with_init(&req.url, &init).map_err(request_failure)?;
        let mut response = Fetch::Request(request)
            .send()
            .await
            .map_err(request_failure)?;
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
}

async fn dispatch(
    plugin: &CfHttpPlugin,
    method: &str,
    input: Payload,
) -> Result<Payload, KernelError> {
    match method {
        "request" => {
            let response = plugin.request(input.parse_json()?).await?;
            Payload::json(&response)
        }
        "request_stream" => {
            let stream_req: http::HttpStreamReq = input.parse_json()?;
            let req = http::HttpRequest {
                method: stream_req.method,
                url: stream_req.url,
                headers: stream_req.headers,
                body: stream_req.body,
            };
            let response = plugin.request(req).await?;
            Payload::json(&response)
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
            tracing::debug!(plugin = PLUGIN_ID, "mounted");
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