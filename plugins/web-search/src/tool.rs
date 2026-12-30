use nacho_contracts::llm::ToolDef;
use nacho_contracts::services;
use nacho_contracts::tools::{InvokeToolReq, InvokeToolRes, RegisterToolReq};
use nacho_contracts::web_search::{WebSearchReq, WebSearchRes};
use serde::Deserialize;
use serde_json::json;

use crate::host::{Host, HostError, call_void, decode};
use crate::manifest::{ID, TOOL_NAME};
use crate::providers;

const DEFAULT_LIMIT: i64 = 5;
const MAX_LIMIT: i64 = 10;
const MAX_SNIPPET_CHARS: usize = 1200;

#[derive(Debug, Deserialize)]
struct SearchArgs {
    query: String,
    #[serde(default)]
    limit: Option<i64>,
}

pub(crate) async fn register<H: Host>(host: &H) {
    let request = RegisterToolReq {
        required_permission: None,
        plugin_id: ID.to_owned(),
        service: services::WEB_SEARCH.to_owned(),
        def: definition(),
    };
    let _ = call_void(host, services::TOOLS, "register_tool", &request).await;
}

pub(crate) async fn unregister<H: Host>(host: &H) {
    let _ = host
        .call(
            services::TOOLS,
            "unregister_plugin",
            json!({ "plugin_id": ID }),
        )
        .await;
}

pub(crate) fn definition() -> ToolDef {
    ToolDef {
        name: TOOL_NAME.to_owned(),
        description: "Search the web for current information beyond your knowledge cutoff. Use this for recent events, releases, documentation, prices, or facts you are unsure about. Returns result titles, URLs, and snippets."
            .to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "What to search the web for"
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": MAX_LIMIT,
                    "description": "Maximum number of results to return (default 5)"
                }
            },
            "required": ["query"]
        }),
    }
}

pub(crate) async fn invoke<H: Host>(
    host: &H,
    request: InvokeToolReq,
) -> Result<InvokeToolRes, HostError> {
    if request.tool_name != TOOL_NAME {
        return Err(HostError::new(
            "unknown_tool",
            format!("web search plugin does not provide tool {}", request.tool_name),
        ));
    }
    let args: SearchArgs = decode(request.arguments)?;
    let query = args.query.trim();
    if query.is_empty() {
        return Err(HostError::new(
            "invalid_arguments",
            "query must not be empty",
        ));
    }
    let limit = args.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let response = providers::search(
        host,
        WebSearchReq {
            query: query.to_owned(),
            provider_id: None,
            limit: u8::try_from(limit).ok(),
        },
    )
    .await?;
    Ok(format_result(&response))
}

fn format_result(response: &WebSearchRes) -> InvokeToolRes {
    let count = response.results.len();
    let summary = match count {
        0 => format!("No results for \"{}\"", response.query),
        1 => format!("1 result via {}", response.provider_label),
        total => format!("{total} results via {}", response.provider_label),
    };
    let mut blocks = Vec::with_capacity(count);
    for result in &response.results {
        blocks.push(format_item(result));
    }
    let output = if blocks.is_empty() {
        "No search results found. Try a different query.".to_owned()
    } else {
        blocks.join("\n\n")
    };
    InvokeToolRes {
        ok: true,
        summary,
        output,
        file_path: None,
        additions: 0,
        deletions: 0,
        backend_used: Some(response.provider_id.clone()),
        exit_code: None,
        images: Vec::new(),
        pending: None,
    }
}

fn format_item(result: &nacho_contracts::web_search::WebSearchResult) -> String {
    let url = markdown_destination(&result.url);
    let title = clean_inline(&result.title);
    let label = if title.is_empty() {
        url.as_str()
    } else {
        title.as_str()
    };
    let mut block = format!("## [{}](<{url}>)", markdown_label(label));
    if let Some(published) = result
        .published
        .as_deref()
        .map(clean_inline)
        .filter(|value| !value.is_empty())
    {
        block.push_str(&format!("\n\nPublished: {published}"));
    }
    let snippet = compact_text(&result.snippet, MAX_SNIPPET_CHARS);
    if !snippet.is_empty() {
        block.push_str("\n\n");
        block.push_str(&snippet);
    }
    block
}

fn clean_inline(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn markdown_label(text: &str) -> String {
    text.replace('[', "(").replace(']', ")")
}

fn markdown_destination(url: &str) -> String {
    url.chars()
        .filter(|ch| !ch.is_whitespace() && !matches!(ch, '<' | '>'))
        .collect()
}

fn compact_text(text: &str, max_chars: usize) -> String {
    let compact = clean_inline(text);
    if compact.chars().count() <= max_chars {
        return compact;
    }
    let prefix: String = compact.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{prefix}…")
}
