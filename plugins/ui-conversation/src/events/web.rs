use nacho_contracts::session::SessionEvent;
use nacho_contracts::ui::{UiNode, UiTone};
use serde_json::Value;

use super::tool_icons::{self, Icon};
use super::tools::{self, compact_snippet, is_ok};
use super::{GroupStatus, ToolIndex, ToolResult, summarize_names};

#[derive(Clone, Copy, PartialEq, Eq)]
enum WebKind {
    Search,
    OpenPage,
    FindInPage,
}

struct WebCall {
    kind: WebKind,
    query: Option<String>,
    queries: Vec<String>,
    url: Option<String>,
    pattern: Option<String>,
}

pub(super) fn is_web(name: &str) -> bool {
    matches!(
        name,
        "web_search"
            | "webSearch"
            | "WebSearch"
            | "search_web"
            | "web_fetch"
            | "webFetch"
            | "WebFetch"
    )
}

pub(super) fn header(event: &SessionEvent, name: &str) -> (Icon, String) {
    let call = parse(event, name);
    match call.kind {
        WebKind::OpenPage => {
            let title = call
                .url
                .as_deref()
                .map(format_url_title)
                .unwrap_or_else(|| "Opening page".to_owned());
            (tool_icons::WEB_FETCH, title)
        }
        WebKind::FindInPage => {
            let title = call
                .pattern
                .as_deref()
                .map(|p| compact_snippet(p, 72))
                .or_else(|| call.url.as_deref().map(format_url_title))
                .unwrap_or_else(|| "Finding in page".to_owned());
            (tool_icons::WEB_FIND, title)
        }
        WebKind::Search => {
            let title = call
                .query
                .as_deref()
                .map(|q| compact_snippet(q, 88))
                .unwrap_or_else(|| "Searching the web".to_owned());
            (tool_icons::WEB_SEARCH, title)
        }
    }
}

pub(super) fn subtitle(
    event: &SessionEvent,
    name: &str,
    result: Option<&ToolResult>,
) -> Option<String> {
    let call = parse(event, name);
    if call.kind == WebKind::FindInPage {
        return call.url.as_deref().map(format_url_title);
    }
    if let Some(summary) = result
        .map(|item| item.summary.trim())
        .filter(|text| is_meaningful_summary(text))
    {
        return Some(summary.to_owned());
    }
    if call.kind == WebKind::OpenPage {
        return open_page_subtitle(&event.payload["output"]);
    }
    search_subtitle(&call, &event.payload["output"])
}

pub(super) fn body(
    event: &SessionEvent,
    name: &str,
    result: Option<&ToolResult>,
) -> Vec<UiNode> {
    if let Some(item) = result
        && !is_ok(item)
    {
        return tools::output(item);
    }
    let call = parse(event, name);
    let markdown = render_markdown(&call, &event.payload["output"], result);
    if markdown.trim().is_empty() {
        return Vec::new();
    }
    vec![UiNode::Markdown {
        id: format!("web-search-{}", event.seq),
        content: markdown,
        stream_smooth: false,
    }]
}

pub(super) fn group(events: &[&SessionEvent], tools: &ToolIndex, settled: bool) -> UiNode {
    let mut stats = WebGroupStats::default();
    let mut children = Vec::with_capacity(events.len());
    for event in events {
        let revised = tools::revised_call(event, tools);
        let effective = revised.as_ref().unwrap_or(event);
        stats.record(effective, tools.result(event), settled);
        children.push(tools::tool_call(event, tools, settled));
    }
    let id = events.first().map_or_else(
        || "tool-web-group".to_owned(),
        |e| tools.ui_id(e, "tool-web-group"),
    );
    let (icon, title) = stats.heading(events.len());
    let subtitle = (!stats.labels.is_empty()).then(|| summarize_names(&stats.labels));
    let tone = if stats.status == GroupStatus::Failed {
        UiTone::Danger
    } else {
        UiTone::Default
    };
    UiNode::Collapsible {
        id,
        title,
        subtitle,
        trailing: Some(group_trailing(&stats.status)),
        icon: Some(icon.svg()),
        tone,
        default_open: false,
        live: stats.status == GroupStatus::Running,
        children,
    }
}

#[derive(Default)]
struct WebGroupStats {
    searches: usize,
    opens: usize,
    finds: usize,
    status: GroupStatus,
    labels: Vec<String>,
}

impl WebGroupStats {
    fn record(&mut self, event: &SessionEvent, result: Option<&ToolResult>, settled: bool) {
        match result {
            None if settled && self.status != GroupStatus::Failed => {
                self.status = GroupStatus::Stopped
            }
            None if !settled && self.status == GroupStatus::Complete => {
                self.status = GroupStatus::Running
            }
            None => {}
            Some(item) => {
                if !is_ok(item) {
                    self.status = GroupStatus::Failed;
                } else if item.stopped && self.status != GroupStatus::Failed {
                    self.status = GroupStatus::Stopped;
                }
            }
        }
        let call = parse(event, tools::tool_name(event));
        match call.kind {
            WebKind::Search => self.searches += 1,
            WebKind::OpenPage => self.opens += 1,
            WebKind::FindInPage => self.finds += 1,
        }
        if let Some(label) = short_group_label(&call)
            && !self.labels.contains(&label)
        {
            self.labels.push(label);
        }
    }

    fn heading(&self, count: usize) -> (Icon, String) {
        if self.opens == count {
            return (tool_icons::WEB_FETCH, format!("Opened {count} pages"));
        }
        if self.finds == count {
            return (tool_icons::WEB_FIND, format!("Searched {count} pages"));
        }
        if self.searches == count {
            let verb = if self.status == GroupStatus::Running && self.labels.is_empty() {
                "Searching the web"
            } else {
                "Searched the web"
            };
            return (tool_icons::WEB_SEARCH, format!("{verb} ({count})"));
        }
        (tool_icons::WEB_FETCH, format!("Web activity ({count})"))
    }
}

fn group_trailing(status: &GroupStatus) -> String {
    match status {
        GroupStatus::Stopped => "stopped".into(),
        GroupStatus::Running => "running".into(),
        GroupStatus::Failed => "failed".into(),
        GroupStatus::Complete => "ok".into(),
    }
}

fn short_group_label(call: &WebCall) -> Option<String> {
    match call.kind {
        WebKind::OpenPage => call.url.as_deref().map(short_url_label),
        WebKind::FindInPage => call
            .pattern
            .as_deref()
            .map(|p| compact_snippet(p, 28))
            .or_else(|| call.url.as_deref().map(short_url_label)),
        WebKind::Search => call.query.as_deref().map(|q| compact_snippet(q, 28)),
    }
}

fn short_url_label(url: &str) -> String {
    let Some(clean) = strip_url_scheme(url) else {
        return compact_snippet(url, 28);
    };
    let clean = clean.trim_end_matches('/');
    if let Some((host, path)) = clean.split_once('/') {
        let last = path
            .rsplit('/')
            .find(|segment| !segment.is_empty())
            .unwrap_or(host);
        return compact_snippet(last, 28);
    }
    compact_snippet(clean, 28)
}

fn parse(event: &SessionEvent, name: &str) -> WebCall {
    let args = &event.payload["arguments"];
    let action = &event.payload["detail"]["action"];
    let action_type = clean_str(&args["action"]).or_else(|| clean_str(&action["type"]));
    let url = clean_str(&args["url"])
        .or_else(|| clean_str(&action["url"]))
        .or_else(|| args.as_str().map(str::trim).filter(|s| looks_like_url(s)))
        .or_else(|| first_result_url(&event.payload["output"], action_type))
        .map(str::to_owned);
    let pattern = clean_str(&args["pattern"])
        .or_else(|| clean_str(&action["pattern"]))
        .map(str::to_owned);
    let queries = collect_queries(&args["queries"], &action["queries"]);
    let kind = resolve_kind(name, action_type, url.is_some(), pattern.is_some());
    let query = resolve_query(kind, args, action, &queries, url.as_deref());
    WebCall {
        kind,
        query,
        queries,
        url,
        pattern,
    }
}

fn resolve_kind(name: &str, action_type: Option<&str>, has_url: bool, has_pattern: bool) -> WebKind {
    match action_type {
        Some("openPage" | "open_page") => WebKind::OpenPage,
        Some("findInPage" | "find_in_page") => WebKind::FindInPage,
        Some("search") => WebKind::Search,
        _ if matches!(name, "web_fetch" | "webFetch" | "WebFetch") => WebKind::OpenPage,
        _ if has_pattern => WebKind::FindInPage,
        _ if has_url => WebKind::OpenPage,
        _ => WebKind::Search,
    }
}

fn resolve_query(
    kind: WebKind,
    args: &Value,
    action: &Value,
    queries: &[String],
    url: Option<&str>,
) -> Option<String> {
    if kind != WebKind::Search {
        return None;
    }
    clean_str(&args["query"])
        .or_else(|| clean_str(&action["query"]))
        .or_else(|| queries.first().map(String::as_str))
        .or_else(|| clean_str(args).filter(|s| Some(*s) != url && !looks_like_url(s)))
        .map(str::to_owned)
}

fn collect_queries(primary: &Value, fallback: &Value) -> Vec<String> {
    let source = if primary.is_array() { primary } else { fallback };
    source
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(clean_str)
        .map(str::to_owned)
        .collect()
}

fn first_result_url<'a>(output: &'a Value, action_type: Option<&str>) -> Option<&'a str> {
    if !matches!(action_type, Some("openPage" | "open_page")) {
        return None;
    }
    output
        .as_array()?
        .first()
        .and_then(|item| clean_str(&item["url"]))
}

fn clean_str(v: &Value) -> Option<&str> {
    v.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn looks_like_url(text: &str) -> bool {
    let Some((scheme, rest)) = text.split_once("://") else {
        return false;
    };
    matches!(scheme, "http" | "https") && !rest.is_empty()
}

fn is_meaningful_summary(text: &str) -> bool {
    !text.is_empty()
        && !matches!(
            text,
            "completed" | "in_progress" | "pending" | "running" | "ok"
        )
}

fn open_page_subtitle(output: &Value) -> Option<String> {
    let item = output.as_array()?.first()?;
    clean_str(&item["title"])
        .or_else(|| clean_str(&item["snippet"]))
        .map(|text| compact_snippet(text, 64))
}

fn search_subtitle(call: &WebCall, output: &Value) -> Option<String> {
    let results = output.as_array();
    let count = results.map_or(0, Vec::len);
    if count == 1 {
        let domain = results
            .and_then(|arr| arr.first())
            .and_then(|item| clean_str(&item["domain"]));
        return Some(domain.map_or_else(
            || "1 result".to_owned(),
            |host| format!("1 result · {host}"),
        ));
    }
    if count > 1 {
        return Some(format!("{count} results"));
    }
    if call.queries.len() > 1 {
        return Some(format!("{} queries", call.queries.len()));
    }
    None
}

fn render_markdown(call: &WebCall, raw_output: &Value, result: Option<&ToolResult>) -> String {
    let mut sections = Vec::new();
    if call.kind == WebKind::FindInPage
        && let Some(pattern) = &call.pattern
    {
        sections.push(format!("Query: `{}`", pattern.replace('`', "'")));
    }
    if call.queries.len() > 1 {
        let joined = call
            .queries
            .iter()
            .map(|q| format!("`{}`", q.replace('`', "'")))
            .collect::<Vec<_>>()
            .join(" · ");
        sections.push(format!("Queries: {joined}"));
    }
    if let Some(items) = raw_output.as_array() {
        let formatted: Vec<String> = items.iter().filter_map(format_result_item).collect();
        if !formatted.is_empty() {
            sections.push(formatted.join("\n\n"));
            return sections.join("\n\n");
        }
    }
    if let Some(text) = result
        .map(|item| item.output.trim())
        .filter(|text| !text.is_empty())
    {
        sections.push(text.to_owned());
        return sections.join("\n\n");
    }
    if let Some(url) = &call.url {
        let dest = markdown_destination(url);
        let label = markdown_label(&format_url_title(url));
        sections.push(format!("[{label}](<{dest}>)"));
    }
    sections.join("\n\n")
}

fn format_result_item(item: &Value) -> Option<String> {
    let url = clean_str(&item["url"]);
    let title = clean_str(&item["title"]);
    let domain = clean_str(&item["domain"]);
    let snippet = clean_str(&item["snippet"]);
    let mut parts = Vec::new();
    if let Some(url) = url {
        let dest = markdown_destination(url);
        let label = title.map_or_else(|| format_url_title(url), str::to_owned);
        let heading = match domain {
            Some(host) if title.is_some() && !label.contains(host) => {
                format!("**[{label}](<{dest}>)** · `{host}`", label = markdown_label(&label))
            }
            _ => format!("**[{label}](<{dest}>)**", label = markdown_label(&label)),
        };
        parts.push(heading);
    } else if let Some(title) = title {
        parts.push(format!("**{title}**"));
    }
    if let Some(snippet) = snippet {
        parts.push(compact_snippet(snippet, 400));
    }
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

pub(super) fn format_url_title(url: &str) -> String {
    let Some(clean) = strip_url_scheme(url) else {
        return compact_snippet(url, 68);
    };
    let clean = clean.trim_end_matches('/');
    if clean.chars().count() <= 68 {
        return clean.to_owned();
    }
    if let Some((host, path)) = clean.split_once('/') {
        let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        if segments.len() >= 3 {
            let tail = format!(
                "{host}/…/{}/{}",
                segments[segments.len() - 2],
                segments[segments.len() - 1]
            );
            return compact_snippet(&tail, 68);
        }
    }
    compact_snippet(clean, 68)
}

fn strip_url_scheme(url: &str) -> Option<&str> {
    let address = url.split(['?', '#']).next()?;
    let address = address.split_once("://").map_or(address, |(_, rest)| rest);
    let authority = address.split('/').next()?;
    let start = authority.rfind('@').map_or(0, |index| index + 1);
    address.get(start..).filter(|text| !text.is_empty())
}

fn markdown_label(text: &str) -> String {
    text.replace('[', "(").replace(']', ")")
}

fn markdown_destination(url: &str) -> String {
    url.chars()
        .filter(|ch| !ch.is_whitespace() && !matches!(ch, '<' | '>'))
        .collect()
}
