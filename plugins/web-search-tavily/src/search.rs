use std::collections::BTreeMap;

use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::providers::{ReadEnvKeyReq, ReadEnvKeyRes};
use nacho_contracts::services;
use nacho_contracts::web_search::{WebSearchProviderRes, WebSearchReq, WebSearchResult};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, decode, encode};

const ENDPOINT: &str = "https://api.tavily.com/search";
const ENV_KEY: &str = "TAVILY_API_KEY";
const DEFAULT_LIMIT: u8 = 5;
const MAX_LIMIT: u8 = 10;
const TIMEOUT_MS: u64 = 25_000;
const MAX_SNIPPET_CHARS: usize = 4000;

#[derive(Debug, Deserialize)]
struct SearchResponse {
    #[serde(default)]
    results: Vec<SearchItem>,
}

#[derive(Debug, Deserialize)]
struct SearchItem {
    #[serde(default)]
    title: Option<String>,
    url: String,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    published_date: Option<String>,
}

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
    decode_results(&http_response.body)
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
    let mut headers = BTreeMap::from([("Content-Type".to_owned(), "application/json".to_owned())]);
    match key {
        Some(key) => {
            headers.insert("Authorization".to_owned(), format!("Bearer {key}"));
        }
        None => {
            headers.insert("X-Tavily-Access-Mode".to_owned(), "keyless".to_owned());
        }
    }
    let body = json!({
        "query": query,
        "search_depth": "basic",
        "chunks_per_source": 3,
        "max_results": limit,
    });
    HttpRequest {
        method: "POST".to_owned(),
        url: ENDPOINT.to_owned(),
        headers,
        body: Some(body.to_string()),
        timeout_ms: Some(TIMEOUT_MS),
    }
}

fn decode_results(body: &str) -> Result<WebSearchProviderRes, HostError> {
    let parsed: SearchResponse = serde_json::from_str(body)
        .map_err(|error| HostError::new("tavily_response", error.to_string()))?;
    let results = parsed
        .results
        .into_iter()
        .filter_map(to_result)
        .collect::<Vec<_>>();
    Ok(WebSearchProviderRes { results })
}

fn to_result(item: SearchItem) -> Option<WebSearchResult> {
    let url = item.url.trim();
    if url.is_empty() {
        return None;
    }
    let url = url.to_owned();
    let title = item
        .title
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| url.clone());
    let snippet = item
        .content
        .map(|value| truncate(value.trim().to_owned(), MAX_SNIPPET_CHARS))
        .unwrap_or_default();
    let published = item
        .published_date
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    Some(WebSearchResult {
        title,
        url,
        snippet,
        published,
    })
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
                .or_else(|| value.pointer("/error/code"))
                .or_else(|| value.get("detail"))
                .or_else(|| value.get("message"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| response.body.trim().chars().take(300).collect());
    HostError::new(
        format!("tavily_http_{}", response.status),
        if message.is_empty() {
            format!("Tavily request failed with HTTP {}", response.status)
        } else {
            message
        },
    )
}
