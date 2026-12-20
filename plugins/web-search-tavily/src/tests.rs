#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::too_many_lines)]

use std::future::Future;
use std::task::{Context as TaskContext, Poll, Waker};

use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::providers::ReadEnvKeyRes;
use nacho_contracts::services;
use nacho_contracts::web_search::{
    INFO_METHOD, SEARCH_METHOD, WebSearchProviderInfo, WebSearchProviderRes,
};
use nacho_kernel::PluginInstance;
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture, decode};
use crate::manifest::{ID, PROVIDES, REQUIRES, SERVICE};
use crate::native::WebSearchTavilyNativePlugin;

#[derive(Default)]
struct FakeHost {
    env_key: Option<String>,
    http_response: Option<Result<HttpResponse, HostError>>,
    requests: Vec<HttpRequest>,
}

impl FakeHost {
    fn handle(&mut self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        if service == services::ENV && method == "read_env_key" {
            return serde_json::to_value(ReadEnvKeyRes {
                value: self.env_key.clone(),
            })
            .map_err(|error| HostError::new("serialize", error.to_string()));
        }
        if service == services::HTTP && method == "request" {
            let request: HttpRequest = decode(input)?;
            self.requests.push(request);
            return match self.http_response.take() {
                Some(Ok(response)) => serde_json::to_value(response)
                    .map_err(|error| HostError::new("serialize", error.to_string())),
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

fn body_json() -> String {
    json!({
        "results": [
            {
                "title": "Rust Language",
                "url": "https://rust-lang.org",
                "content": "Fast and safe systems language.",
                "published_date": "2026-01-02"
            },
            {
                "url": "https://example.org/no-title",
                "content": ""
            },
            {
                "title": "Missing URL",
                "url": "   ",
                "content": "should be skipped"
            }
        ]
    })
    .to_string()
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
    let plugin = WebSearchTavilyNativePlugin::default();
    let manifest = plugin.describe();
    assert_eq!(manifest.id, ID);
    assert_eq!(manifest.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(manifest.provides, PROVIDES.to_vec());
    assert_eq!(manifest.requires, REQUIRES.to_vec());

    let host = std::sync::Mutex::new(FakeHost::default());
    let info: WebSearchProviderInfo =
        call(&host, INFO_METHOD, Value::Null).and_then(decode).unwrap();
    assert_eq!(info.id, "tavily");
    assert_eq!(info.label, "Tavily");
    assert_eq!(info.priority, 90);
    assert!(info.available);
}

#[test]
fn searches_with_api_key_and_parses_results() {
    let host = std::sync::Mutex::new(FakeHost {
        env_key: Some("tvly-secret".to_owned()),
        http_response: Some(Ok(response(200, &body_json()))),
        ..FakeHost::default()
    });
    let result = search(&host, json!({ "query": "rust", "limit": 2 })).unwrap();
    assert_eq!(result.results.len(), 2);
    assert_eq!(result.results[0].title, "Rust Language");
    assert_eq!(result.results[0].snippet, "Fast and safe systems language.");
    assert_eq!(result.results[0].published.as_deref(), Some("2026-01-02"));
    assert_eq!(result.results[1].title, "https://example.org/no-title");
    assert!(result.results[1].snippet.is_empty());

    let guard = host.lock().unwrap();
    let request = &guard.requests[0];
    assert_eq!(request.method, "POST");
    assert_eq!(request.url, "https://api.tavily.com/search");
    assert_eq!(request.headers["Authorization"], "Bearer tvly-secret");
    assert!(!request.headers.contains_key("X-Tavily-Access-Mode"));
    let body: Value = serde_json::from_str(request.body.as_deref().unwrap()).unwrap();
    assert_eq!(body["query"], "rust");
    assert_eq!(body["search_depth"], "basic");
    assert_eq!(body["chunks_per_source"], 3);
    assert_eq!(body["max_results"], 2);
}

#[test]
fn uses_keyless_mode_when_no_key_is_configured() {
    let host = std::sync::Mutex::new(FakeHost {
        http_response: Some(Ok(response(200, &body_json()))),
        ..FakeHost::default()
    });
    search(&host, json!({ "query": "rust" })).unwrap();
    let guard = host.lock().unwrap();
    let request = &guard.requests[0];
    assert_eq!(request.headers["X-Tavily-Access-Mode"], "keyless");
    assert!(!request.headers.contains_key("Authorization"));
    let body: Value = serde_json::from_str(request.body.as_deref().unwrap()).unwrap();
    assert_eq!(body["max_results"], 5);
}

#[test]
fn reports_http_errors_with_api_messages() {
    let host = std::sync::Mutex::new(FakeHost {
        http_response: Some(Ok(response(
            429,
            r#"{"error":{"code":"ip_rate_limit_exceeded","message":"Too many requests"}}"#,
        ))),
        ..FakeHost::default()
    });
    let error = search(&host, json!({ "query": "rust" })).unwrap_err();
    assert_eq!(error.code, "tavily_http_429");
    assert_eq!(error.message, "Too many requests");

    let host = std::sync::Mutex::new(FakeHost {
        http_response: Some(Ok(response(200, "not json"))),
        ..FakeHost::default()
    });
    let error = search(&host, json!({ "query": "rust" })).unwrap_err();
    assert_eq!(error.code, "tavily_response");
}

#[test]
fn rejects_empty_query_without_calling_http() {
    let host = std::sync::Mutex::new(FakeHost::default());
    let error = search(&host, json!({ "query": " " })).unwrap_err();
    assert_eq!(error.code, "invalid_arguments");
    assert!(host.lock().unwrap().requests.is_empty());
}

#[test]
fn unknown_service_or_method_is_rejected() {
    let host = std::sync::Mutex::new(FakeHost::default());
    let error = block_on(api::dispatch(&host, "service.other", SEARCH_METHOD, Value::Null))
        .unwrap_err();
    assert_eq!(error.code, "unknown_method");
    let error = call(&host, "nope", Value::Null).unwrap_err();
    assert_eq!(error.code, "unknown_method");
}
