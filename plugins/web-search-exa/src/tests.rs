#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::too_many_lines, clippy::cognitive_complexity)]

use std::future::Future;
use std::task::{Context as TaskContext, Poll, Waker};

use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::providers::ReadEnvKeyRes;
use nacho_contracts::services;
use nacho_contracts::web_search::{SEARCH_METHOD, WebSearchProviderRes};
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture, decode, encode};
use crate::manifest::SERVICE;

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
