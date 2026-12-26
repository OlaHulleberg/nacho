use nacho_contracts::session::SessionEvent;
use nacho_contracts::ui::{Axis, ButtonVariant, NodeStyle, TextSize, UiNode, UiTone};
use serde_json::{Value, json};

use crate::nodes::{self, Action};

use super::tool_icons::{self, Icon};
use super::{ToolIndex, ToolResult, execution, web};

pub(super) fn tool_call(event: &SessionEvent, tools: &ToolIndex, settled: bool) -> UiNode {
    let revised = revised_call(event, tools);
    let event = revised.as_ref().unwrap_or(event);
    let result = tools.result(event);
    let succeeded = result.is_none_or(is_ok);
    let name = tool_name(event);
    if name == "attach_file"
        && succeeded
        && result.is_none_or(|item| !item.stopped)
        && let Some(output) = tools.attachment_results.get(&event.seq)
    {
        return output.inline(event.seq);
    }
    let id = if execution::is_exec(name) {
        execution::card_id(event)
    } else {
        tools.ui_id(event, "tool")
    };
    let tone = if succeeded {
        UiTone::Default
    } else {
        UiTone::Danger
    };
    let mut children = Vec::new();
    if let Some(preview) = super::patch::preview(event, tools) {
        children.push(preview);
    }
    children.extend(tool_body(event, name, result));
    if event.payload["source"] == "external" {
        children.extend(activity_details(event, &id, result.is_none()));
    }
    let (icon, title) = header(event, name, result);
    let subtitle = tool_subtitle(event, name, result)
        .or_else(|| event.payload["progress"].as_str().map(str::to_owned))
        .filter(|text| *text != title);
    let collapsible = UiNode::Collapsible {
        id: id.clone(),
        title,
        subtitle,
        trailing: Some(tool_trailing(name, result, settled)),
        icon: Some(icon.svg()),
        tone,
        default_open: false,
        live: !settled && result.is_none(),
        children,
    };
    let collapsible = super::stamp(event, collapsible);
    let links = spawned_thread_links(name, result, &id);
    with_links(collapsible, links)
}

fn with_links(collapsible: UiNode, links: Vec<UiNode>) -> UiNode {
    if links.is_empty() {
        return collapsible;
    }
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(3),
            ..NodeStyle::default()
        },
        vec![
            collapsible,
            nodes::boxed(
                NodeStyle {
                    axis: Axis::Horizontal,
                    padding_x: Some(22),
                    gap: Some(6),
                    ..NodeStyle::default()
                },
                links,
            ),
        ],
    )
}

pub(super) fn revised_call(event: &SessionEvent, tools: &ToolIndex) -> Option<SessionEvent> {
    tools.revisions.get(&event.seq).map(|fields| {
        let mut updated = event.clone();
        for (&key, &value) in fields {
            updated.payload[key] = value.clone();
        }
        if let Some(text) = tools.streamed.get(&event.seq) {
            updated.payload["output"] = json!(text);
        }
        updated
    })
}

fn activity_details(event: &SessionEvent, id: &str, live: bool) -> Vec<UiNode> {
    let mut nodes = Vec::new();
    let v = &event.payload;
    let images = [&v["content"], &v["output"], &v["output"]["content"]];
    for (i, b) in images
        .into_iter()
        .find_map(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
    {
        if let Some(image) = super::activity::image(&format!("{id}-image-{i}"), b) {
            nodes.push(image);
        }
    }
    if live && let Some(text) = v["output"].as_str().filter(|s| !s.is_empty()) {
        nodes.push(UiNode::Code {
            value: text.into(),
            language: None,
        });
    }
    nodes
}

fn tool_body(event: &SessionEvent, name: &str, result: Option<&ToolResult>) -> Vec<UiNode> {
    if execution::is_exec(name) {
        return execution::body(event, name, result);
    }
    if web::is_web(name) {
        return web::body(event, name, result);
    }
    let mut children = match result {
        Some(item) => output(item),
        None => Vec::new(),
    };
    let details = call_input(event);
    if !details.is_empty() {
        children.push(UiNode::Collapsible {
            id: format!("tool-details-{}", event.seq),
            title: "Details".into(),
            subtitle: Some(raw_name(event).to_owned()),
            trailing: None,
            icon: None,
            tone: UiTone::Muted,
            default_open: false,
            live: false,
            children: details,
        });
    }
    children
}

fn spawned_thread_links(name: &str, result: Option<&ToolResult>, call_id: &str) -> Vec<UiNode> {
    if !matches!(name, "swarm_add" | "delegate_task" | "launch_thread") {
        return Vec::new();
    }
    let Some(item) = result else {
        return Vec::new();
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&item.output) else {
        return Vec::new();
    };
    let mut targets: Vec<(String, String)> = Vec::new();
    if let Some(arr) = parsed.get("spawned").and_then(Value::as_array) {
        for member in arr {
            if let (Some(n), Some(sid)) = (
                member.get("name").and_then(Value::as_str),
                member.get("session_id").and_then(Value::as_str),
            ) {
                targets.push((format!("Watch @{n}"), sid.to_owned()));
            }
        }
    }
    if let Some(sid) = parsed.pointer("/task/child_session_id").and_then(Value::as_str) {
        let label = parsed
            .pointer("/task/title")
            .and_then(Value::as_str)
            .map_or_else(|| "Watch subagent".to_owned(), |t| format!("Watch {t}"));
        targets.push((compact_snippet(&label, 30), sid.to_owned()));
    }
    if let Some(sid) = parsed.pointer("/session/id").and_then(Value::as_str) {
        let label = parsed
            .pointer("/session/title")
            .and_then(Value::as_str)
            .map_or_else(|| "Open thread".to_owned(), |t| format!("Open {t}"));
        targets.push((compact_snippet(&label, 30), sid.to_owned()));
    }
    targets
        .into_iter()
        .map(|(label, sid)| {
            Action::new(
                &format!("watch-{call_id}-{sid}"),
                "service.ui.shell",
                "select_session",
            )
            .icon("arrow-up-right")
            .label(&label)
            .variant(ButtonVariant::Ghost)
            .payload(json!({ "session_id": sid }))
            .build()
        })
        .collect()
}

pub(super) fn is_ok(result: &ToolResult) -> bool {
    result
        .ok
        .unwrap_or_else(|| result.exit_code.is_none_or(|code| code == 0))
}

pub(super) fn call_input(event: &SessionEvent) -> Vec<UiNode> {
    if let Some(code) = event.payload["code"]
        .as_str()
        .filter(|code| !code.trim().is_empty())
        && event.payload["arguments"].is_null()
    {
        let language = event
            .payload
            .get("language")
            .and_then(Value::as_str)
            .unwrap_or("shell");
        return vec![UiNode::Code {
            value: code.to_owned(),
            language: Some(language.to_owned()),
        }];
    }
    let Some(args) = event.payload.get("arguments") else {
        return Vec::new();
    };
    if args.is_null() {
        return Vec::new();
    }
    let formatted = serde_json::to_string_pretty(args).unwrap_or_else(|_| args.to_string());
    vec![UiNode::Code {
        value: formatted,
        language: Some("json".to_owned()),
    }]
}

pub(super) fn arg_str<'a>(event: &'a SessionEvent, key: &str) -> Option<&'a str> {
    event
        .payload
        .get("arguments")
        .and_then(|args| args.get(key))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

fn arg_u64(event: &SessionEvent, key: &str) -> Option<u64> {
    event
        .payload
        .get("arguments")
        .and_then(|args| args.get(key))
        .and_then(Value::as_u64)
}

pub(super) fn compact_snippet(text: &str, max_chars: usize) -> String {
    let first = text.lines().next().unwrap_or(text).trim();
    if first.chars().count() <= max_chars {
        return first.to_owned();
    }
    let prefix: String = first.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{prefix}…")
}

fn header(event: &SessionEvent, name: &str, result: Option<&ToolResult>) -> (Icon, String) {
    if execution::is_exec(name) {
        return execution::header(event, name);
    }
    if web::is_web(name) {
        return web::header(event, name);
    }
    if name == "call_mcp_tool" {
        let title = mcp_wrapper_tool(event).unwrap_or_else(|| raw_name(event));
        return (tool_icons::EXTENSION, title.to_owned());
    }
    let Some(icon) = tool_icons::lookup(name) else {
        let raw = raw_name(event);
        let icon = if name != raw || raw.starts_with("mcp_") {
            tool_icons::EXTENSION
        } else {
            tool_icons::TOOL
        };
        return (icon, raw.to_owned());
    };
    let title = match name {
        "read_file" => {
            arg_str(event, "path").or_else(|| result.and_then(|item| item.file_path.as_deref()))
        }
        "write_file" | "edit_file" => {
            let path = arg_str(event, "path")
                .or_else(|| result.and_then(|item| item.file_path.as_deref()));
            let title = path.map_or_else(
                || icon.label.to_owned(),
                |path| format!("Edited {}", relative_path(path)),
            );
            return (icon, title);
        }
        "list_files" | "plugin_load_file" => arg_str(event, "path"),
        "search_files" | "list_threads" => arg_str(event, "query"),
        "ask_user" | "launch_thread" | "swarm_title" => arg_str(event, "title"),
        "delegate_task" => arg_str(event, "title").or_else(|| arg_str(event, "task")),
        "orchestrator_capabilities" => arg_str(event, "search"),
        "task_status" | "task_cancel" => arg_str(event, "task_id"),
        "read_thread" | "wait_thread" | "send_to_thread" | "set_thread_archived" => {
            arg_str(event, "thread_id")
        }
        "swarm_post" => arg_str(event, "body"),
        "swarm_add" | "swarm_kill" => {
            let worker = arg_str(event, "name").map(|worker| format!("@{worker}"));
            return (icon, worker.unwrap_or_else(|| icon.label.to_owned()));
        }
        "nacho_docs" => arg_str(event, "topic"),
        "ui_register_surface" | "ui_remove_surface" => arg_str(event, "surface_id"),
        "plugin_scaffold" | "plugin_repo_add" => arg_str(event, "name"),
        "plugin_repo_refresh" => arg_str(event, "repo_id"),
        _ => arg_str(event, "plugin_id"),
    };
    let title = title
        .filter(|text| !text.trim().is_empty())
        .unwrap_or(icon.label);
    let title = match name {
        "swarm_post" | "delegate_task" => compact_snippet(title, 96),
        _ => title.to_owned(),
    };
    (icon, title)
}

fn relative_path(path: &str) -> &str {
    let trimmed = path.trim();
    trimmed.strip_prefix("./").unwrap_or(trimmed)
}

fn tool_subtitle(
    event: &SessionEvent,
    name: &str,
    result: Option<&ToolResult>,
) -> Option<String> {
    if name == "read_file" {
        return match (arg_u64(event, "start_line"), arg_u64(event, "end_line")) {
            (Some(start), Some(end)) => Some(format!("L{start}-{end}")),
            (Some(start), None) => Some(format!("L{start}+")),
            _ => None,
        };
    }
    if matches!(name, "write_file" | "edit_file") {
        return None;
    }
    if execution::is_exec(name) {
        return execution::subtitle(result?);
    }
    if web::is_web(name) {
        return web::subtitle(event, name, result);
    }
    if name == "call_mcp_tool"
        && let Some(server) = mcp_wrapper_server(event)
    {
        return Some(server.to_owned());
    }
    let item = result?;
    if !item.summary.is_empty() {
        return Some(item.summary.clone());
    }
    if let Some(backend) = item.backend_used.as_ref().filter(|s| !s.is_empty()) {
        return Some(backend.clone());
    }
    item.file_path.clone()
}

fn tool_trailing(name: &str, result: Option<&ToolResult>, settled: bool) -> String {
    let Some(item) = result else {
        return if settled {
            "stopped".to_owned()
        } else {
            "running".to_owned()
        };
    };
    if item.stopped {
        return "stopped".into();
    }
    if !is_ok(item) {
        return "failed".into();
    }
    if item.additions > 0 || item.deletions > 0 {
        return format!("+{} -{}", item.additions, item.deletions);
    }
    if matches!(name, "write_file" | "edit_file") && is_ok(item) {
        return "+0 -0".to_owned();
    }
    "ok".to_owned()
}

fn raw_name(event: &SessionEvent) -> &str {
    event.payload["name"]
        .as_str()
        .or_else(|| event.payload["tool"].as_str())
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| {
            if event.payload["code"].is_string() || arg_str(event, "code").is_some() {
                "code_exec"
            } else if arg_str(event, "command").is_some() {
                "run_command"
            } else {
                "Unknown tool"
            }
        })
}

pub(super) fn mcp_wrapper_server(event: &SessionEvent) -> Option<&str> {
    let args = &event.payload["arguments"];
    let meta = &event.payload["metadata"];
    [
        &args["ServerName"],
        &args["serverName"],
        &args["server_name"],
        &args["server"],
        &meta["ServerName"],
        &meta["serverName"],
        &meta["server_name"],
        &meta["server"],
    ]
    .into_iter()
    .filter_map(Value::as_str)
    .map(str::trim)
    .find(|s| !s.is_empty())
}

fn mcp_wrapper_tool(event: &SessionEvent) -> Option<&str> {
    let args = &event.payload["arguments"];
    [&args["ToolName"], &args["toolName"], &args["tool_name"]]
        .into_iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .find(|s| !s.is_empty())
}

pub(super) fn is_bound_mcp_wrapper(event: &SessionEvent) -> bool {
    if event.payload["source"] != "external" {
        return false;
    }
    matches!(
        tool_name(event),
        "call_mcp_tool" | "list_resources" | "read_resource"
    ) && mcp_wrapper_server(event) == Some("nacho")
}

pub(super) fn tool_name(event: &SessionEvent) -> &str {
    let raw = raw_name(event);
    let local = raw.rsplit("__").next().unwrap_or(raw);
    local.rsplit(':').next().unwrap_or(local)
}

pub(super) fn output(result: &ToolResult) -> Vec<UiNode> {
    let mut children = Vec::new();
    if !is_ok(result) && !result.summary.is_empty() && result.summary != result.output {
        children.push(nodes::text(&result.summary, TextSize::Sm, UiTone::Danger));
    }
    if !result.output.is_empty() {
        children.push(UiNode::Code {
            value: result.output.clone(),
            language: None,
        });
    }
    if !result.stdout.is_empty() {
        children.push(UiNode::Code {
            value: result.stdout.clone(),
            language: None,
        });
    }
    if !result.stderr.is_empty() {
        children.push(UiNode::Code {
            value: result.stderr.clone(),
            language: None,
        });
    }
    if !result.files_modified.is_empty() {
        children.push(nodes::text(
            format!("modified: {}", result.files_modified.join(", ")),
            TextSize::Xs,
            UiTone::Muted,
        ));
    }
    children
}

