#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::too_many_lines)]

use std::future::Future;
use std::task::{Context as TaskContext, Poll, Waker};

use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::providers::ReadEnvKeyRes;
use nacho_contracts::services;
use nacho_contracts::web_search::{SEARCH_METHOD, WebSearchProviderRes};
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture, decode};
use crate::manifest::SERVICE;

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
