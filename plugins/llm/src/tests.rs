use std::collections::BTreeMap;
use std::sync::Mutex;

use nacho_contracts::http::{HttpRequest, HttpResponse};
use serde_json::{Value, json};

use crate::api;
use crate::fault::Fault;
use crate::rt::block_on;
use crate::transport::Transport;

struct FakeTransport {
    requests: Mutex<Vec<HttpRequest>>,
    status: u16,
    body: String,
}

impl FakeTransport {
    fn new(status: u16, body: &str) -> Self {
        Self {
            requests: Mutex::new(Vec::new()),
            status,
            body: body.to_owned(),
        }
    }

    fn sent(&self) -> Vec<HttpRequest> {
        self.requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl Transport for FakeTransport {
    async fn request(&self, request: &HttpRequest) -> Result<HttpResponse, Fault> {
        self.requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(request.clone());
        Ok(HttpResponse {
            status: self.status,
            headers: BTreeMap::new(),
            body: self.body.clone(),
        })
    }
}

fn call(transport: &FakeTransport, body: &Value) -> Value {
    let bytes = serde_json::to_vec(body).expect("encode request");
    block_on(api::handle(transport, "complete", &bytes)).expect("complete succeeds")
}

fn openai_request() -> Value {
    json!({
        "config": {
            "provider": "openai-compatible",
            "model": "gpt-4o-mini",
            "api_key": "sk-test",
            "max_tokens": 64
        },
        "messages": [ { "role": "user", "content": "hello" } ],
        "tools": [
            { "name": "code_exec", "description": "run code", "parameters": { "type": "object" } }
        ]
    })
}

fn mock_request(messages: Value, tools: Value) -> Value {
    json!({
        "config": { "provider": "mock", "model": "mock" },
        "messages": messages,
        "tools": tools
    })
}

fn code_exec_tool() -> Value {
    json!([ { "name": "code_exec", "description": "run code", "parameters": {} } ])
}

#[test]
fn declares_llm_capability() {
    let manifest = crate::manifest();
    assert_eq!(manifest.id, "nacho.llm");
    assert_eq!(manifest.version, "0.1.0");
    assert!(manifest.provides.iter().any(|key| key == "service.llm"));
    assert!(manifest.requires.iter().any(|key| key == "service.http"));
}

#[test]
fn openai_posts_chat_completion_and_parses_reply() {
    let transport = FakeTransport::new(
        200,
        r#"{"choices":[{"message":{"content":"hi"},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":2}}"#,
    );
    let reply = call(&transport, &openai_request());
    assert_eq!(reply["content"], json!("hi"));
    assert_eq!(reply["finish_reason"], json!("stop"));
    assert_eq!(reply["usage"]["prompt_tokens"], json!(3));
    assert_eq!(reply["usage"]["completion_tokens"], json!(2));
    let sent = transport.sent();
    let request = sent.first().expect("request");
    assert_eq!(request.method, "POST");
    assert_eq!(request.url, "https://api.openai.com/v1/chat/completions");
    assert_eq!(
        request.headers.get("Authorization").map(String::as_str),
        Some("Bearer sk-test")
    );
    assert_eq!(
        request.headers.get("Content-Type").map(String::as_str),
        Some("application/json")
    );
    let body: Value =
        serde_json::from_str(request.body.as_deref().unwrap_or_default()).expect("body");
    assert_eq!(body["model"], json!("gpt-4o-mini"));
    assert_eq!(body["max_tokens"], json!(64));
    assert_eq!(body["messages"][0]["role"], json!("user"));
    assert_eq!(body["messages"][0]["content"], json!("hello"));
    assert_eq!(body["tools"][0]["type"], json!("function"));
    assert_eq!(body["tools"][0]["function"]["name"], json!("code_exec"));
}

#[test]
fn honors_custom_base_url_and_omits_optional_fields() {
    let transport = FakeTransport::new(200, r#"{"choices":[{"message":{"content":"ok"}}]}"#);
    let request = json!({
        "config": {
            "provider": "openai-compatible",
            "model": "m",
            "base_url": "https://gateway.local/v1/"
        },
        "messages": [ { "role": "user", "content": "hi" } ]
    });
    let reply = call(&transport, &request);
    assert_eq!(reply["finish_reason"], json!("stop"));
    let sent = transport.sent();
    let request = sent.first().expect("request");
    assert_eq!(request.url, "https://gateway.local/v1/chat/completions");
    assert!(!request.headers.contains_key("Authorization"));
    let body: Value =
        serde_json::from_str(request.body.as_deref().unwrap_or_default()).expect("body");
    assert!(body.get("tools").is_none());
    assert!(body.get("max_tokens").is_none());
}

#[test]
fn surfaces_provider_http_errors() {
    let transport = FakeTransport::new(429, "rate limited");
    let bytes = serde_json::to_vec(&openai_request()).expect("encode");
    let error = block_on(api::handle(&transport, "complete", &bytes)).expect_err("must fail");
    assert_eq!(error.code, "http_status");
    assert!(error.message.contains("429"));
}

#[test]
fn parses_tool_calls_from_provider() {
    let body = r#"{"choices":[{"message":{"content":null,"tool_calls":[{"id":"call_9","type":"function","function":{"name":"code_exec","arguments":"{\"code\":\"ls\"}"}}]},"finish_reason":"tool_calls"}]}"#;
    let transport = FakeTransport::new(200, body);
    let reply = call(&transport, &openai_request());
    assert_eq!(reply["content"], json!(""));
    assert_eq!(reply["tool_calls"][0]["id"], json!("call_9"));
    assert_eq!(reply["tool_calls"][0]["name"], json!("code_exec"));
    assert_eq!(reply["tool_calls"][0]["arguments"], json!("{\"code\":\"ls\"}"));
    assert_eq!(reply["finish_reason"], json!("tool_calls"));
}

#[test]
fn mock_requests_code_exec_with_default_arguments() {
    let transport = FakeTransport::new(200, "");
    let request = mock_request(
        json!([ { "role": "user", "content": "build it" } ]),
        code_exec_tool(),
    );
    let reply = call(&transport, &request);
    assert_eq!(reply["tool_calls"][0]["id"], json!("call_1"));
    assert_eq!(reply["tool_calls"][0]["name"], json!("code_exec"));
    assert_eq!(reply["finish_reason"], json!("tool_calls"));
    let raw = reply["tool_calls"][0]["arguments"]
        .as_str()
        .unwrap_or_default();
    let arguments: Value = serde_json::from_str(raw).expect("arguments json");
    assert_eq!(arguments["language"], json!("nacho-script"));
    assert_eq!(arguments["backend"], json!("auto"));
    assert!(
        arguments["code"]
            .as_str()
            .unwrap_or_default()
            .contains("Hello from Nacho!")
    );
    assert!(transport.sent().is_empty());
}

#[test]
fn mock_extracts_explicit_arguments() {
    let transport = FakeTransport::new(200, "");
    let request = mock_request(
        json!([ { "role": "user", "content": "mock:exec:{\"code\":\"echo hi\"}" } ]),
        code_exec_tool(),
    );
    let reply = call(&transport, &request);
    assert_eq!(
        reply["tool_calls"][0]["arguments"],
        json!("{\"code\":\"echo hi\"}")
    );
}

#[test]
fn mock_summarizes_tool_output_after_tool_reply() {
    let transport = FakeTransport::new(200, "");
    let request = mock_request(
        json!([
            { "role": "user", "content": "build it" },
            {
                "role": "assistant",
                "content": "",
                "tool_calls": [ { "id": "call_1", "name": "code_exec", "arguments": "{}" } ]
            },
            { "role": "tool", "content": "wrote hello.txt", "tool_call_id": "call_1" }
        ]),
        code_exec_tool(),
    );
    let reply = call(&transport, &request);
    assert_eq!(reply["finish_reason"], json!("stop"));
    assert_eq!(reply["content"], json!("Done. Tool output: wrote hello.txt"));
    assert!(
        reply["tool_calls"]
            .as_array()
            .map(Vec::is_empty)
            .unwrap_or(false)
    );
}

#[test]
fn mock_replies_to_user_when_no_tools_are_passed() {
    let transport = FakeTransport::new(200, "");
    let request = mock_request(json!([ { "role": "user", "content": "hello" } ]), json!([]));
    let reply = call(&transport, &request);
    assert_eq!(reply["finish_reason"], json!("stop"));
    assert_eq!(reply["content"], json!("Mock reply: hello"));
}

#[test]
fn rejects_unknown_provider() {
    let transport = FakeTransport::new(200, "");
    let body = json!({
        "config": { "provider": "nope", "model": "m" },
        "messages": []
    });
    let bytes = serde_json::to_vec(&body).expect("encode");
    let error = block_on(api::handle(&transport, "complete", &bytes)).expect_err("must fail");
    assert_eq!(error.code, "unknown_provider");
}