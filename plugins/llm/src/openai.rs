use std::collections::BTreeMap;

use nacho_contracts::http::HttpRequest;
use nacho_contracts::llm::{ChatMessage, CompleteReq, CompleteRes, TokenUsage, ToolCall, ToolDef};
use serde_json::{Map, Value, json};

use crate::fault::Fault;
use crate::transport::Transport;

pub const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";
const PATH: &str = "/chat/completions";

pub async fn complete<T: Transport + Sync>(
    transport: &T,
    request: &CompleteReq,
) -> Result<CompleteRes, Fault> {
    let response = transport.request(&build_request(request)).await?;
    if !(200..300).contains(&response.status) {
        return Err(Fault::new(
            "http_status",
            format!("provider returned {}: {}", response.status, response.body),
        ));
    }
    parse_response(&response.body)
}

pub fn build_request(request: &CompleteReq) -> HttpRequest {
    HttpRequest {
        method: "POST".to_owned(),
        url: format!("{}{PATH}", base_url(&request.config.base_url)),
        headers: headers(request),
        body: Some(body(request).to_string()),
    }
}

fn base_url(configured: &Option<String>) -> String {
    configured
        .as_deref()
        .unwrap_or(DEFAULT_BASE_URL)
        .trim_end_matches('/')
        .to_owned()
}

fn headers(request: &CompleteReq) -> BTreeMap<String, String> {
    let mut headers = BTreeMap::new();
    headers.insert("Content-Type".to_owned(), "application/json".to_owned());
    if let Some(api_key) = &request.config.api_key {
        headers.insert("Authorization".to_owned(), format!("Bearer {api_key}"));
    }
    headers
}

fn body(request: &CompleteReq) -> Value {
    let mut body = Map::new();
    body.insert("model".to_owned(), Value::from(request.config.model.clone()));
    body.insert(
        "messages".to_owned(),
        Value::Array(request.messages.iter().map(message).collect()),
    );
    if !request.tools.is_empty() {
        body.insert(
            "tools".to_owned(),
            Value::Array(request.tools.iter().map(tool).collect()),
        );
    }
    if let Some(max_tokens) = request.config.max_tokens {
        body.insert("max_tokens".to_owned(), Value::from(max_tokens));
    }
    Value::Object(body)
}

fn message(message: &ChatMessage) -> Value {
    let mut body = Map::new();
    body.insert("role".to_owned(), Value::from(message.role.clone()));
    body.insert("content".to_owned(), Value::from(message.content.clone()));
    if !message.tool_calls.is_empty() {
        body.insert(
            "tool_calls".to_owned(),
            Value::Array(message.tool_calls.iter().map(call).collect()),
        );
    }
    if let Some(call_id) = &message.tool_call_id {
        body.insert("tool_call_id".to_owned(), Value::from(call_id.clone()));
    }
    Value::Object(body)
}

fn call(call: &ToolCall) -> Value {
    json!({
        "id": call.id,
        "type": "function",
        "function": { "name": call.name, "arguments": call.arguments }
    })
}

fn tool(tool: &ToolDef) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": tool.name,
            "description": tool.description,
            "parameters": tool.parameters
        }
    })
}

pub fn parse_response(raw: &str) -> Result<CompleteRes, Fault> {
    let value: Value = serde_json::from_str(raw)?;
    let choice = value
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .ok_or_else(|| Fault::new("provider_response", "response contains no choices"))?;
    Ok(CompleteRes {
        content: content(choice),
        tool_calls: tool_calls(choice),
        finish_reason: choice
            .get("finish_reason")
            .and_then(Value::as_str)
            .unwrap_or("stop")
            .to_owned(),
        usage: usage(&value),
    })
}

fn content(choice: &Value) -> String {
    choice
        .get("message")
        .and_then(|message| message.get("content"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn tool_calls(choice: &Value) -> Vec<ToolCall> {
    choice
        .get("message")
        .and_then(|message| message.get("tool_calls"))
        .and_then(Value::as_array)
        .map(|calls| calls.iter().filter_map(parse_call).collect())
        .unwrap_or_default()
}

fn parse_call(call: &Value) -> Option<ToolCall> {
    let function = call.get("function")?;
    Some(ToolCall {
        id: call.get("id").and_then(Value::as_str).unwrap_or_default().to_owned(),
        name: function.get("name").and_then(Value::as_str)?.to_owned(),
        arguments: function
            .get("arguments")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
    })
}

fn usage(value: &Value) -> Option<TokenUsage> {
    let usage = value.get("usage")?;
    Some(TokenUsage {
        prompt_tokens: tokens(usage.get("prompt_tokens")),
        completion_tokens: tokens(usage.get("completion_tokens")),
    })
}

fn tokens(value: Option<&Value>) -> u32 {
    value
        .and_then(Value::as_u64)
        .and_then(|count| u32::try_from(count).ok())
        .unwrap_or(0)
}