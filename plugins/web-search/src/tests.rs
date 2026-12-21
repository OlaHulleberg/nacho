#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::too_many_lines, clippy::too_many_arguments)]

use std::collections::BTreeMap;
use std::future::Future;
use std::task::{Context as TaskContext, Poll, Waker};

use nacho_contracts::llm::ToolDef;
use nacho_contracts::services;
use nacho_contracts::tools::{InvokeToolReq, InvokeToolRes, RegisterToolReq};
use nacho_contracts::web_search::{
    INFO_METHOD, SEARCH_METHOD, WebSearchProviderInfo, WebSearchProviderRes, WebSearchReq,
    WebSearchRes, WebSearchResult,
};
use nacho_kernel::PluginInstance;
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture, decode, encode};
use crate::manifest::{ID, PROVIDES, REQUIRES, TOOL_NAME};
use crate::native::WebSearchNativePlugin;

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

fn invoke(
    host: &std::sync::Mutex<FakeHost>,
    name: &str,
    arguments: Value,
) -> Result<InvokeToolRes, HostError> {
    let request = InvokeToolReq {
        session_id: "s1".to_owned(),
        tool_name: name.to_owned(),
        arguments,
        invocation: None,
    };
    call(host, "invoke_tool", encode(&request).unwrap()).and_then(decode)
}

#[test]
fn manifest_matches_contract_and_tool_registers_on_mount() {
    let plugin = WebSearchNativePlugin::default();
    let manifest = plugin.describe();
    assert_eq!(manifest.id, ID);
    assert_eq!(manifest.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(manifest.provides, PROVIDES.to_vec());
    assert_eq!(manifest.requires, REQUIRES.to_vec());

    let host = std::sync::Mutex::new(FakeHost::default());
    block_on(api::mount(&host)).unwrap();
    {
        let guard = host.lock().unwrap();
        assert_eq!(guard.registered.len(), 1);
        let request = &guard.registered[0];
        assert_eq!(request.plugin_id, ID);
        assert_eq!(request.service, services::WEB_SEARCH);
        assert_eq!(request.def.name, TOOL_NAME);
        assert_eq!(request.def.parameters["required"], json!(["query"]));
        assert!(request.def.parameters["properties"]["limit"]["maximum"].is_number());
    }
    block_on(api::unmount(&host));
    assert_eq!(host.lock().unwrap().unregistered, vec![ID.to_owned()]);
}

#[test]
fn searches_highest_priority_available_provider_and_ignores_unavailable() {
    let mut host = FakeHost::default();
    host.add_provider(
        "tavily",
        "Tavily",
        90,
        true,
        reply(vec![result("Tavily", "https://tavily.test", "tavily")]),
    );
    host.add_provider(
        "exa",
        "Exa",
        100,
        true,
        reply(vec![result("Exa", "https://exa.test", "exa")]),
    );
    host.add_provider(
        "disabled",
        "Disabled",
        200,
        false,
        reply(vec![result("Disabled", "https://disabled.test", "")]),
    );
    let host = std::sync::Mutex::new(host);
    let response = search(&host, json!({ "query": "  rust language  ", "limit": 3 })).unwrap();
    assert_eq!(response.query, "rust language");
    assert_eq!(response.provider_id, "exa");
    assert_eq!(response.provider_label, "Exa");
    assert_eq!(response.results.len(), 1);
    assert_eq!(response.results[0].title, "Exa");
    let guard = host.lock().unwrap();
    assert_eq!(guard.searches.len(), 1);
    let (service, request) = &guard.searches[0];
    assert!(service.ends_with(".exa"));
    assert_eq!(request.query, "rust language");
    assert_eq!(request.limit, Some(3));
}

#[test]
fn explicit_provider_selection_and_unknown_or_unavailable_errors() {
    let mut host = FakeHost::default();
    host.add_provider(
        "tavily",
        "Tavily",
        90,
        true,
        reply(vec![result("Tavily", "https://tavily.test", "tavily")]),
    );
    host.add_provider(
        "exa",
        "Exa",
        100,
        true,
        reply(vec![result("Exa", "https://exa.test", "exa")]),
    );
    let host = std::sync::Mutex::new(host);
    let response = search(
        &host,
        json!({ "query": "rust", "provider_id": "tavily" }),
    )
    .unwrap();
    assert_eq!(response.provider_id, "tavily");

    let missing = search(&host, json!({ "query": "rust", "provider_id": "nope" })).unwrap_err();
    assert_eq!(missing.code, "web_search_provider_not_found");

    host.lock()
        .unwrap()
        .infos
        .get_mut("service.web_search_provider.tavily")
        .unwrap()
        .available = false;
    let unavailable =
        search(&host, json!({ "query": "rust", "provider_id": "tavily" })).unwrap_err();
    assert_eq!(unavailable.code, "web_search_provider_unavailable");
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

#[test]
fn lists_sorted_providers_and_degrades_when_none_are_active() {
    let mut host = FakeHost::default();
    host.add_provider("slow", "Slow", 10, true, reply(Vec::new()));
    host.add_provider("fast", "Fast", 100, true, reply(Vec::new()));
    host.active_services.push(services::TOOLS.to_owned());
    let host = std::sync::Mutex::new(host);
    let listed = call(&host, "list_providers", Value::Null).unwrap();
    let ids: Vec<_> = listed["providers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|provider| provider["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["fast", "slow"]);

    let empty = std::sync::Mutex::new(FakeHost {
        active_services: vec![services::TOOLS.to_owned()],
        ..FakeHost::default()
    });
    let listed = call(&empty, "list_providers", Value::Null).unwrap();
    assert!(listed["providers"].as_array().unwrap().is_empty());
    let error = search(&empty, json!({ "query": "rust" })).unwrap_err();
    assert_eq!(error.code, "web_search_unavailable");
}

#[test]
fn empty_queries_fail_before_calling_providers() {
    let mut host = FakeHost::default();
    host.add_provider("exa", "Exa", 100, true, reply(Vec::new()));
    let host = std::sync::Mutex::new(host);
    let error = search(&host, json!({ "query": "   " })).unwrap_err();
    assert_eq!(error.code, "invalid_arguments");
    assert!(host.lock().unwrap().searches.is_empty());
}

#[test]
fn tool_invocation_formats_markdown_results_and_clamps_limit() {
    let mut host = FakeHost::default();
    host.add_provider(
        "exa",
        "Exa",
        100,
        true,
        reply(vec![result(
            "Rust [lang]",
            "https://en.wikipedia.org/wiki/Rust_(programming_language)",
            "  First line\nsecond line  ",
        )]),
    );
    let host = std::sync::Mutex::new(host);
    let response = invoke(
        &host,
        TOOL_NAME,
        json!({ "query": "rust lang", "limit": 99 }),
    )
    .unwrap();
    assert!(response.ok);
    assert_eq!(response.summary, "1 result via Exa");
    assert_eq!(response.backend_used.as_deref(), Some("exa"));
    assert_eq!(
        response.output,
        "## [Rust (lang)](<https://en.wikipedia.org/wiki/Rust_(programming_language)>)\n\nPublished: 2026-01-02\n\nFirst line second line"
    );
    assert_eq!(host.lock().unwrap().searches[0].1.limit, Some(10));

    host.lock().unwrap().replies.insert(
        "service.web_search_provider.exa".to_owned(),
        reply(Vec::new()),
    );
    let empty = invoke(&host, TOOL_NAME, json!({ "query": "nothing" })).unwrap();
    assert_eq!(empty.summary, "No results for \"nothing\"");
    assert_eq!(
        empty.output,
        "No search results found. Try a different query."
    );

    let empty_query = invoke(&host, TOOL_NAME, json!({ "query": " " })).unwrap_err();
    assert_eq!(empty_query.code, "invalid_arguments");
    let wrong_tool = invoke(&host, "other", json!({ "query": "x" })).unwrap_err();
    assert_eq!(wrong_tool.code, "unknown_tool");
}

#[test]
fn unknown_service_and_method_are_rejected() {
    let host = std::sync::Mutex::new(FakeHost::default());
    let service_error =
        block_on(api::dispatch(&host, "service.other", "search", Value::Null)).unwrap_err();
    assert_eq!(service_error.code, "unknown_method");
    let method_error = call(&host, "nope", Value::Null).unwrap_err();
    assert_eq!(method_error.code, "unknown_method");
}

#[test]
fn tool_definition_is_stable() {
    let def: ToolDef = crate::tool::definition();
    assert_eq!(def.name, "web_search");
    assert!(def.description.contains("current information"));
}
