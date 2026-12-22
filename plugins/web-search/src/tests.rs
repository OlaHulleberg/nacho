#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::too_many_lines, clippy::too_many_arguments)]

use std::collections::BTreeMap;
use std::future::Future;
use std::task::{Context as TaskContext, Poll, Waker};

use nacho_contracts::services;
use nacho_contracts::tools::RegisterToolReq;
use nacho_contracts::web_search::{
    INFO_METHOD, SEARCH_METHOD, WebSearchProviderInfo, WebSearchProviderRes, WebSearchReq,
    WebSearchRes, WebSearchResult,
};
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture, decode, encode};

#[derive(Default)]
struct FakeHost {
    active_services: Vec<String>,
    infos: BTreeMap<String, WebSearchProviderInfo>,
    replies: BTreeMap<String, Result<WebSearchProviderRes, HostError>>,
    registered: Vec<RegisterToolReq>,
    unregistered: Vec<String>,
    searches: Vec<(String, WebSearchReq)>,
}

impl FakeHost {
    fn add_provider(
        &mut self,
        id: &str,
        label: &str,
        priority: i32,
        available: bool,
        reply: Result<WebSearchProviderRes, HostError>,
    ) {
        let service = format!("{}{}", services::WEB_SEARCH_PROVIDER_PREFIX, id);
        self.active_services.push(service.clone());
        self.infos.insert(
            service.clone(),
            WebSearchProviderInfo {
                id: id.to_owned(),
                label: label.to_owned(),
                description: String::new(),
                priority,
                available,
            },
        );
        self.replies.insert(service, reply);
    }

    fn handle(&mut self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        if service == services::KERNEL_CONTROL && method == "status" {
            return Ok(json!({ "active_services": self.active_services }));
        }
        if service == services::TOOLS && method == "register_tool" {
            self.registered.push(decode(input)?);
            return Ok(Value::Null);
        }
        if service == services::TOOLS && method == "unregister_plugin" {
            if let Some(plugin_id) = input.get("plugin_id").and_then(Value::as_str) {
                self.unregistered.push(plugin_id.to_owned());
            }
            return Ok(Value::Null);
        }
        if !service.starts_with(services::WEB_SEARCH_PROVIDER_PREFIX) {
            return Err(HostError::new("service_not_found", service));
        }
        if method == INFO_METHOD {
            return self
                .infos
                .get(service)
                .ok_or_else(|| HostError::new("unknown_provider", service))
                .and_then(encode);
        }
        if method == SEARCH_METHOD {
            let request: WebSearchReq = decode(input)?;
            self.searches.push((service.to_owned(), request));
            return match self.replies.get(service) {
                Some(Ok(response)) => encode(response),
                Some(Err(error)) => Err(error.clone()),
                None => Err(HostError::new("unknown_provider", service)),
            };
        }
        Err(HostError::new("unknown_method", method))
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

fn result(title: &str, url: &str, snippet: &str) -> WebSearchResult {
    WebSearchResult {
        title: title.to_owned(),
        url: url.to_owned(),
        snippet: snippet.to_owned(),
        published: Some("2026-01-02".to_owned()),
    }
}

fn reply(results: Vec<WebSearchResult>) -> Result<WebSearchProviderRes, HostError> {
    Ok(WebSearchProviderRes { results })
}

fn call(host: &std::sync::Mutex<FakeHost>, method: &str, input: Value) -> Result<Value, HostError> {
    block_on(api::dispatch(host, services::WEB_SEARCH, method, input))
}

fn search(host: &std::sync::Mutex<FakeHost>, input: Value) -> Result<WebSearchRes, HostError> {
    call(host, "search", input).and_then(decode)
}

#[test]
fn failover_tries_next_provider_and_reports_combined_failure() {
    let mut host = FakeHost::default();
    host.add_provider(
        "exa",
        "Exa",
        100,
        true,
        Err(HostError::new("http_429", "rate limited")),
    );
    host.add_provider(
        "tavily",
        "Tavily",
        90,
        true,
        reply(vec![result("Fallback", "https://fallback.test", "ok")]),
    );
    let host = std::sync::Mutex::new(host);
    let response = search(&host, json!({ "query": "rust" })).unwrap();
    assert_eq!(response.provider_id, "tavily");
    assert_eq!(response.results[0].title, "Fallback");
    assert_eq!(host.lock().unwrap().searches.len(), 2);

    host.lock().unwrap().replies.insert(
        "service.web_search_provider.tavily".to_owned(),
        Err(HostError::new("http_500", "server error")),
    );
    let error = search(&host, json!({ "query": "rust" })).unwrap_err();
    assert_eq!(error.code, "web_search_failed");
    assert!(error.message.contains("Exa: rate limited"));
    assert!(error.message.contains("Tavily: server error"));
}
