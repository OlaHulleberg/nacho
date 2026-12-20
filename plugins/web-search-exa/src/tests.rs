#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::too_many_lines, clippy::cognitive_complexity)]

use std::future::Future;
use std::task::{Context as TaskContext, Poll, Waker};

use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::providers::ReadEnvKeyRes;
use nacho_contracts::services;
use nacho_contracts::web_search::{
    INFO_METHOD, SEARCH_METHOD, WebSearchProviderInfo, WebSearchProviderRes, WebSearchReq,
};
use nacho_kernel::PluginInstance;
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture, decode, encode};
use crate::manifest::{ID, PROVIDES, REQUIRES, SERVICE};
use crate::native::WebSearchExaNativePlugin;

#[derive(Default)]
struct FakeHost {
    env_key: Option<String>,
    http_response: Option<Result<HttpResponse, HostError>>,
    requests: Vec<HttpRequest>,
    env_calls: usize,
}

impl FakeHost {
    fn handle(&mut self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        if service == services::ENV && method == "read_env_key" {
            self.env_calls += 1;
            return encode(&ReadEnvKeyRes {
                value: self.env_key.clone(),
            });
        }
        if service == services::HTTP && method == "request" {
            let request: HttpRequest = decode(input)?;
            self.requests.push(request);
            return match self.http_response.take() {
                Some(Ok(response)) => encode(&response),
                Some(Err(error)) => Err(error),
                None => Err(HostError::new("no_response", "missing fake response")),
            };
        }
        Err(HostError::new("service_not_found", service))
    }
}

impl Host for std::sync::Mutex<FakeHost> {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        Box::pin(async move {
            let mut guard = self.lock().unwrap_or_else(|error| error.into_inner());
            guard.handle(service, method, input)
        })
    }
}

fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let mut context = TaskContext::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(value) = future.as_mut().poll(&mut context) {
            return value;
        }
    }
}

fn response(status: u16, body: &str) -> HttpResponse {
    HttpResponse {
        status,
        headers: Default::default(),
        body: body.to_owned(),
    }
}

fn sse_body() -> String {
    let text = "Title: Rust Programming Language\nURL: https://rust-lang.org/\nPublished: N/A\nHighlights:\n## Why Rust?\n\nFast and safe.\n\n---\n\nTitle: Rust (programming language)\nURL: https://en.wikipedia.org/wiki/Rust\nPublished: 2026-12-17T01:58:43.000Z\nHighlights:\nA general-purpose language.";
    let payload = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "result": { "content": [{ "type": "text", "text": text }] }
    });
    format!(
        "event: message\ndata: {{\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}}\n\nevent: message\ndata: {payload}\n\n"
    )
}

fn call(host: &std::sync::Mutex<FakeHost>, method: &str, input: Value) -> Result<Value, HostError> {
    block_on(api::dispatch(host, SERVICE, method, input))
}

fn search(
    host: &std::sync::Mutex<FakeHost>,
    input: Value,
) -> Result<WebSearchProviderRes, HostError> {
    call(host, SEARCH_METHOD, input).and_then(decode)
}

#[test]
fn manifest_and_provider_info_are_stable() {
    let plugin = WebSearchExaNativePlugin::default();
    let manifest = plugin.describe();
    assert_eq!(manifest.id, ID);
    assert_eq!(manifest.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(manifest.provides, PROVIDES.to_vec());
    assert_eq!(manifest.requires, REQUIRES.to_vec());

    let host = std::sync::Mutex::new(FakeHost::default());
    let info: WebSearchProviderInfo = call(&host, INFO_METHOD, Value::Null).and_then(decode).unwrap();
    assert_eq!(info.id, "exa");
    assert_eq!(info.label, "Exa");
    assert_eq!(info.priority, 100);
    assert!(info.available);
}

#[test]
fn search_uses_mcp_endpoint_parses_sse_and_sends_api_key_header() {
    let host = std::sync::Mutex::new(FakeHost {
        env_key: Some("key with/+chars".to_owned()),
        http_response: Some(Ok(response(200, &sse_body()))),
        ..FakeHost::default()
    });
    let response = search(&host, json!({ "query": "rust", "limit": 3 })).unwrap();
    assert_eq!(response.results.len(), 2);
    assert_eq!(response.results[0].title, "Rust Programming Language");
    assert_eq!(response.results[0].url, "https://rust-lang.org/");
    assert_eq!(response.results[0].published, None);
    assert!(response.results[0].snippet.contains("Fast and safe."));
    assert_eq!(
        response.results[1].published.as_deref(),
        Some("2026-12-17T01:58:43.000Z")
    );
    let guard = host.lock().unwrap();
    assert_eq!(guard.env_calls, 1);
    let request = &guard.requests[0];
    assert_eq!(request.method, "POST");
    assert_eq!(request.url, "https://mcp.exa.ai/mcp");
    assert_eq!(request.headers["x-api-key"], "key with/+chars");
    assert_eq!(request.headers["Accept"], "application/json, text/event-stream");
    let body: Value = serde_json::from_str(request.body.as_deref().unwrap()).unwrap();
    assert_eq!(body["method"], "tools/call");
    assert_eq!(body["params"]["name"], "web_search_exa");
    assert_eq!(body["params"]["arguments"]["query"], "rust");
    assert_eq!(body["params"]["arguments"]["numResults"], 3);
}

#[test]
fn search_works_keyless_with_json_response_and_plain_jsonrpc_body() {
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "result": { "content": [{ "type": "text", "text": "Title: Hit\nURL: https://hit.test\nText: Body" }] }
    })
    .to_string();
    let host = std::sync::Mutex::new(FakeHost {
        http_response: Some(Ok(response(200, &body))),
        ..FakeHost::default()
    });
    let response = search(&host, json!({ "query": "query" })).unwrap();
    assert_eq!(response.results.len(), 1);
    assert_eq!(response.results[0].title, "Hit");
    assert_eq!(response.results[0].snippet, "Body");
    let guard = host.lock().unwrap();
    assert_eq!(guard.requests[0].url, "https://mcp.exa.ai/mcp");
    assert!(!guard.requests[0].headers.contains_key("x-api-key"));
    let body: Value = serde_json::from_str(guard.requests[0].body.as_deref().unwrap()).unwrap();
    assert_eq!(body["params"]["arguments"]["numResults"], 5);
}

#[test]
fn reports_http_jsonrpc_and_tool_errors() {
    let host = std::sync::Mutex::new(FakeHost {
        http_response: Some(Ok(response(
            429,
            r#"{"error":{"message":"rate limited"}}"#,
        ))),
        ..FakeHost::default()
    });
    let error = search(&host, json!({ "query": "rust" })).unwrap_err();
    assert_eq!(error.code, "exa_http_429");
    assert_eq!(error.message, "rate limited");

    let host = std::sync::Mutex::new(FakeHost {
        http_response: Some(Ok(response(
            200,
            r#"{"jsonrpc":"2.0","id":1,"error":{"message":"bad request"}}"#,
        ))),
        ..FakeHost::default()
    });
    let error = search(&host, json!({ "query": "rust" })).unwrap_err();
    assert_eq!(error.code, "exa_search");
    assert_eq!(error.message, "bad request");

    let host = std::sync::Mutex::new(FakeHost {
        http_response: Some(Ok(response(
            200,
            r#"{"result":{"isError":true,"content":[{"type":"text","text":"quota exhausted"}]}}"#,
        ))),
        ..FakeHost::default()
    });
    let error = search(&host, json!({ "query": "rust" })).unwrap_err();
    assert_eq!(error.code, "exa_search");
    assert_eq!(error.message, "quota exhausted");

    let host = std::sync::Mutex::new(FakeHost {
        http_response: Some(Ok(response(200, "not json"))),
        ..FakeHost::default()
    });
    let error = search(&host, json!({ "query": "rust" })).unwrap_err();
    assert_eq!(error.code, "exa_response");
}

#[test]
fn rejects_empty_query_without_calling_http() {
    let host = std::sync::Mutex::new(FakeHost::default());
    let error = search(&host, json!({ "query": "  " })).unwrap_err();
    assert_eq!(error.code, "invalid_arguments");
    let guard = host.lock().unwrap();
    assert!(guard.requests.is_empty());
    assert_eq!(guard.env_calls, 0);
}

#[test]
fn unknown_service_or_method_is_rejected() {
    let host = std::sync::Mutex::new(FakeHost::default());
    let input = encode(&WebSearchReq {
        query: "rust".to_owned(),
        provider_id: None,
        limit: None,
    })
    .unwrap();
    assert_eq!(
        block_on(api::dispatch(&host, "service.other", SEARCH_METHOD, input))
            .unwrap_err()
            .code,
        "unknown_method"
    );
    assert_eq!(
        call(&host, "nope", Value::Null).unwrap_err().code,
        "unknown_method"
    );
}
