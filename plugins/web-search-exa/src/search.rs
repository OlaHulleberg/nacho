use std::collections::BTreeMap;

use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::providers::{ReadEnvKeyReq, ReadEnvKeyRes};
use nacho_contracts::services;
use nacho_contracts::web_search::{WebSearchProviderRes, WebSearchReq, WebSearchResult};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, decode, encode};

const ENDPOINT: &str = "https://mcp.exa.ai/mcp";
const ENV_KEY: &str = "EXA_API_KEY";
const DEFAULT_LIMIT: u8 = 5;
const MAX_LIMIT: u8 = 10;
const TIMEOUT_MS: u64 = 25_000;
const MAX_SNIPPET_CHARS: usize = 4000;
const BLOCK_SEPARATOR: &str = "\n\n---\n\n";

pub(crate) async fn search<H: Host>(
    host: &H,
    request: WebSearchReq,
) -> Result<WebSearchProviderRes, HostError> {
    let query = request.query.trim();
    if query.is_empty() {
        return Err(HostError::new(
            "invalid_arguments",
            "query must not be empty",
        ));
    }
    let limit = request.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let key = env_key(host).await;
    let http_response: HttpResponse = call_json(
        host,
        services::HTTP,
        "request",
        &build_request(query, limit, key.as_deref()),
    )
    .await?;
    if !(200..300).contains(&http_response.status) {
        return Err(http_error(&http_response));
    }
    let text = extract_text(&http_response.body)?;
    Ok(WebSearchProviderRes {
        results: parse_results(&text),
    })
}

async fn env_key<H: Host>(host: &H) -> Option<String> {
    let request = ReadEnvKeyReq {
        env_var: ENV_KEY.to_owned(),
    };
    let input = encode(&request).ok()?;
    let response = host
        .call(services::ENV, "read_env_key", input)
        .await
        .ok()?;
    let parsed: ReadEnvKeyRes = decode(response).ok()?;
    parsed
        .value
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn build_request(query: &str, limit: u8, key: Option<&str>) -> HttpRequest {
    let headers = BTreeMap::from([
        ("Content-Type".to_owned(), "application/json".to_owned()),
        (
            "Accept".to_owned(),
            "application/json, text/event-stream".to_owned(),
        ),
    ]);
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "web_search_exa",
            "arguments": { "query": query, "numResults": limit }
        }
    });
    HttpRequest {
        method: "POST".to_owned(),
        url: endpoint(key),
        headers,
        body: Some(body.to_string()),
        timeout_ms: Some(TIMEOUT_MS),
    }
}

fn endpoint(key: Option<&str>) -> String {
    match key {
        Some(key) => format!("{ENDPOINT}?exaApiKey={}", percent_encode(key)),
        None => ENDPOINT.to_owned(),
    }
}

fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn extract_text(body: &str) -> Result<String, HostError> {
    let payload = parse_payload(body)?;
    if let Some(error) = payload.get("error") {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Exa search failed");
        return Err(HostError::new("exa_search", message.to_owned()));
    }
    let result = payload.get("result").ok_or_else(response_error)?;
    let text = content_text(result);
    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        return Err(HostError::new(
            "exa_search",
            text.unwrap_or_else(|| "Exa search returned an error".to_owned()),
        ));
    }
    text.ok_or_else(|| {
        HostError::new("exa_response", "Exa response did not include text content")
    })
}

fn parse_payload(body: &str) -> Result<Value, HostError> {
    let trimmed = body.trim();
    if trimmed.starts_with('{') {
        return parse_response_value(trimmed);
    }
    for line in trimmed.lines() {
        let Some(data) = line.trim().strip_prefix("data:") else {
            continue;
        };
        let data = data.trim();
        if data.is_empty() {
            continue;
        }
        if let Ok(value) = parse_response_value(data) {
            return Ok(value);
        }
    }
    Err(HostError::new(
        "exa_response",
        "Exa returned an empty or invalid response",
    ))
}

fn parse_response_value(text: &str) -> Result<Value, HostError> {
    let value: Value = serde_json::from_str(text.trim())
        .map_err(|error| HostError::new("exa_response", error.to_string()))?;
    if value.get("method").is_some() {
        return Err(HostError::new("exa_response", "not a response message"));
    }
    Ok(value)
}

fn content_text(result: &Value) -> Option<String> {
    let items = result.get("content")?.as_array()?;
    let texts: Vec<&str> = items
        .iter()
        .filter_map(|item| item.get("text").and_then(Value::as_str))
        .filter(|text| !text.trim().is_empty())
        .collect();
    (!texts.is_empty()).then(|| texts.join("\n"))
}

fn parse_results(text: &str) -> Vec<WebSearchResult> {
    let normalized = text.replace("\r\n", "\n");
    normalized
        .split(BLOCK_SEPARATOR)
        .filter_map(parse_block)
        .collect()
}

fn parse_block(block: &str) -> Option<WebSearchResult> {
    let url = field(block, "URL:")?;
    let title = field(block, "Title:").unwrap_or_else(|| url.clone());
    let published = field(block, "Published:").filter(|value| value != "N/A");
    let snippet = section(block, &["Highlights:", "Text:"])
        .map(|value| truncate(value, MAX_SNIPPET_CHARS))
        .unwrap_or_default();
    Some(WebSearchResult {
        title,
        url,
        snippet,
        published,
    })
}

fn field(block: &str, prefix: &str) -> Option<String> {
    block.lines().find_map(|line| {
        let value = line.trim().strip_prefix(prefix)?.trim();
        (!value.is_empty() && value != "N/A").then(|| value.to_owned())
    })
}

fn section(block: &str, prefixes: &[&str]) -> Option<String> {
    let mut lines = block.lines();
    while let Some(line) = lines.next() {
        let trimmed = line.trim_start();
        if let Some(prefix) = prefixes
            .iter()
            .find(|prefix| trimmed.starts_with(**prefix))
        {
            let mut parts = vec![trimmed[prefix.len()..].trim().to_owned()];
            parts.extend(lines.map(str::to_owned));
            return Some(parts.join("\n").trim().to_owned()).filter(|text| !text.is_empty());
        }
    }
    None
}

fn truncate(text: String, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text;
    }
    let prefix: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{prefix}…")
}

fn http_error(response: &HttpResponse) -> HostError {
    let message = serde_json::from_str::<Value>(&response.body)
        .ok()
        .and_then(|value| {
            value
                .pointer("/error/message")
                .or_else(|| value.get("message"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| response.body.trim().chars().take(300).collect());
    HostError::new(
        format!("exa_http_{}", response.status),
        if message.is_empty() {
            format!("Exa request failed with HTTP {}", response.status)
        } else {
            message
        },
    )
}

fn response_error() -> HostError {
    HostError::new("exa_response", "Exa response did not include a result")
}
