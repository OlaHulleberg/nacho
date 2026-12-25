use std::collections::BTreeMap;

use nacho_contracts::session::SessionEvent;
use nacho_contracts::ui::{ImageFit, ImageSourceSpec, TextSize, UiNode, UiTone};
use serde_json::Value;

use super::{ToolResult, tools};
use crate::nodes;

#[derive(Default)]
pub(super) struct Activity {
    groups: BTreeMap<String, Group>,
    revisions: BTreeMap<(String, String), String>,
}

impl Activity {
    pub fn collect(events: &[SessionEvent]) -> Self {
        let mut state = Self::default();
        for e in events.iter().filter(|e| e.kind == "agent_activity") {
            let kind = e.payload["kind"].as_str().unwrap_or_default();
            let data = body(&e.payload["data"]);
            if kind == "segment_revision"
                && let Some(id) = segment(&e.payload, data)
                && let Some(text) = data["text"].as_str()
            {
                state.revisions.insert(id, text.into());
            }
            let Some(key) = group(kind, data) else {
                continue;
            };
            let slot = state.groups.entry(key).or_default();
            slot.last = e.seq;
            slot.apply(kind, data);
        }
        state
    }

    pub fn revision(&self, e: &SessionEvent) -> Option<&str> {
        let id = segment(&e.payload, &e.payload)?;
        self.revisions.get(&id).map(String::as_str)
    }

    pub fn node(&self, e: &SessionEvent) -> Option<UiNode> {
        let kind = e.payload["kind"].as_str()?;
        let data = body(&e.payload["data"]);
        let id = format!("activity-{}-{}", e.session_id, e.seq);
        let content = data
            .get("content")
            .filter(|c| c.is_object())
            .unwrap_or(data);
        if kind == "content"
            && let Some(node) = image(&id, content)
        {
            return Some(node);
        }
        let text = if let Some(key) = group(kind, data) {
            let summary = self.groups.get(&key)?;
            if summary.last != e.seq {
                return None;
            }
            summary.text()
        } else {
            description(kind, data).unwrap_or_default()
        };
        let label = label(kind)?;
        let severity = data["severity"].as_str().or_else(|| data["level"].as_str());
        let tone = match severity {
            Some("error") => UiTone::Danger,
            Some("warning") => UiTone::Warning,
            _ if matches!(kind, "permission_denied" | "stream_gap") => UiTone::Warning,
            _ => UiTone::Muted,
        };
        if text.is_empty() {
            return None;
        }
        if kind == "notice" || kind == "stream_gap" {
            return Some(nodes::text(&text, TextSize::Sm, tone));
        }
        Some(UiNode::Collapsible {
            id: id.clone(),
            title: label.into(),
            subtitle: Some(tools::compact_snippet(&text, 110)),
            icon: None,
            trailing: None,
            tone,
            default_open: false,
            live: false,
            children: vec![UiNode::Markdown {
                id: format!("{id}-body"),
                content: text,
                stream_smooth: false,
            }],
        })
    }
}

fn segment(payload: &Value, data: &Value) -> Option<(String, String)> {
    let id = data["segment_id"].as_str()?;
    Some((
        payload["operation_id"].as_str().unwrap_or_default().into(),
        id.into(),
    ))
}

#[derive(Default)]
struct Group {
    last: u64,
    title: String,
    detail: String,
    parts: Vec<(String, String)>,
}

impl Group {
    fn text(&self) -> String {
        let heading = [self.title.as_str(), self.detail.as_str()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        let text = self
            .parts
            .iter()
            .map(|(_, part)| part.as_str())
            .collect::<String>();
        [heading, text]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    fn apply(&mut self, kind: &str, d: &Value) {
        if kind == "subagent" {
            return self.child(d);
        }
        if kind == "compaction" {
            if let Some(status) = d["status"].as_str() {
                self.detail = status.into();
            }
            if let Some(summary) = d.get("summary") {
                self.parts.clear();
                self.part("", &output(summary), false);
            } else if let Some(text) = d["content"]["text"]
                .as_str()
                .or_else(|| d["content"].as_str())
            {
                self.part("", text, true);
            } else if let Some(status) = compaction(d) {
                self.detail = status;
            }
            return;
        }
        if let Some(delta) = d["delta"].as_str() {
            self.part("", delta, true);
        } else if kind == "session_message" {
            if let Some(content) = d.get("content") {
                self.part(
                    "",
                    &output(content),
                    d["sessionUpdate"] == "session_message_chunk",
                );
            } else if let Some(text) = d["text"].as_str() {
                self.part("", text, false);
            }
        } else if let Some(text) = description(kind, d) {
            self.parts.clear();
            self.detail = text;
        } else if matches!(kind, "retry" | "goal") && d.is_null() {
            self.detail.clear();
        }
    }

    fn child(&mut self, d: &Value) {
        if let Some(title) = d
            .get("title")
            .or_else(|| d.get("name"))
            .or_else(|| d.get("agentPath"))
        {
            self.title = title.as_str().unwrap_or_default().into();
        }
        let status = d["status"]
            .as_str()
            .or_else(|| d["kind"].as_str())
            .or_else(|| d["outcome"].as_str());
        if let Some(state) = d.get("state") {
            self.detail = state["status"]
                .as_str()
                .or_else(|| state["state"].as_str())
                .unwrap_or_default()
                .into();
        } else if let Some(status) = status {
            self.detail = status.into();
        }
        let update = &d["update"];
        if update["sessionUpdate"] == "user_message_chunk" {
            return;
        }
        let id = update["messageId"]
            .as_str()
            .or_else(|| d["id"].as_str())
            .unwrap_or_default();
        let delta = d["delta"]
            .as_str()
            .or_else(|| update["content"]["text"].as_str());
        if let Some(delta) = delta {
            self.part(id, delta, true);
        } else if let Some(text) = d["text"]
            .as_str()
            .or_else(|| d["output"].as_str())
            .or_else(|| d["message"].as_str())
            .or_else(|| d["error"]["message"].as_str())
        {
            self.part(id, text, false);
        } else if let Some(desc) = d.get("description") {
            self.part("description", desc.as_str().unwrap_or_default(), false);
        }
    }

    fn part(&mut self, id: &str, text: &str, append: bool) {
        if let Some((_, body)) = self.parts.iter_mut().find(|(key, _)| key == id) {
            if append {
                body.push_str(text);
            } else {
                text.clone_into(body);
            }
        } else {
            self.parts.push((id.into(), text.into()));
        }
    }
}

fn compaction(d: &Value) -> Option<String> {
    if let Some(err) = d["error"]["message"]
        .as_str()
        .or_else(|| d["error"].as_str())
    {
        return Some(err.into());
    }
    if d["status"].is_string() {
        return None;
    }
    if d["completed"] == false {
        return Some("Compacting context…".into());
    }
    if let Some(length) = d["summaryLength"].as_u64() {
        return Some(format!("Context compacted · {length} characters"));
    }
    Some("Context compacted".into())
}

fn body(data: &Value) -> &Value {
    if data.get("method").is_some() {
        data.get("params").unwrap_or(data)
    } else {
        data
    }
}

fn group(kind: &str, d: &Value) -> Option<String> {
    let id = match kind {
        "plan" => d["planId"]
            .as_str()
            .or_else(|| d["plan"]["planId"].as_str())
            .or_else(|| d["plan"]["id"].as_str()),
        "task" => d["task_id"].as_str(),
        "subagent" => [
            "childSessionId",
            "parent_id",
            "sessionId",
            "agentThreadId",
            "id",
        ]
        .into_iter()
        .find_map(|k| d[k].as_str()),
        "compaction" => d["compactionId"]
            .as_str()
            .or_else(|| d["messageId"].as_str())
            .or_else(|| d["id"].as_str()),
        "session_message" => {
            return Some(format!(
                "{kind}:{}:{}",
                d["owner"].as_str().unwrap_or_default(),
                d["messageId"].as_str().unwrap_or_default()
            ));
        }
        "hook" => d["hook_id"].as_str().or_else(|| d["id"].as_str()),
        "retry" | "diff" | "commands" | "mode" | "configuration" | "goal" | "queue"
        | "rate_limits" => None,
        _ => return None,
    };
    Some(format!("{kind}:{}", id.unwrap_or_default()))
}

fn label(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "plan" => "Plan",
        "goal" => "Goal",
        "diff" => "Changes",
        "retry" => "Retrying",
        "task" => "Task",
        "subagent" => "Agent",
        "notice" | "stream_gap" => "Notice",
        "content" => "Attachment",
        "citation" | "annotation" => "References",
        "compaction" => "Context compaction",
        "session_message" => "Message",
        "session_info" => "Session",
        "mode" => "Mode",
        "commands" => "Commands",
        "configuration" => "Configuration",
        "authentication" => "Sign-in",
        "rate_limits" => "Usage limits",
        "permission_denied" => "Permission declined",
        "tool_summary" => "Tool summary",
        "hook" => "Hook",
        "review" => "Review",
        "artifact" => "Artifact",
        "queue" => "Queue",
        "command_output" => "Command output",
        "model" => "Model",
        "reset" => "Conversation reset",
        "checkpoint" => "Checkpoint",
        "structured_output" => "Structured output",
        "suggestion" => "Suggestion",
        "reasoning_summary" => "Thought",
        "memory" => "Memory",
        "integration" => "Integration",
        "function_output" => "Tool output",
        "cost" => "Usage cost",
        "resumed_turn" => "Previous turn",
        _ => return None,
    })
}

fn retry(d: &Value) -> Option<String> {
    let reason = d["error"]["message"]
        .as_str()
        .or_else(|| d["error"]["data"]["message"].as_str())
        .or_else(|| d["message"].as_str())
        .or_else(|| d["detail"].as_str())
        .or_else(|| d["error"].as_str());
    let attempt = d["attempt"].as_u64().or_else(|| d["retryAttempt"].as_u64());
    match (attempt, reason) {
        (Some(n), Some(reason)) => Some(format!("Attempt {n} · {reason}")),
        (Some(n), None) => Some(format!("Attempt {n}")),
        (None, _) => reason.map(str::to_owned),
    }
}

fn status_description(kind: &str, d: &Value) -> Option<String> {
    if let Some(error) = d["error"]["message"]
        .as_str()
        .or_else(|| d["error"].as_str())
        .filter(|message| !message.trim().is_empty())
    {
        return titled(d, Some(error));
    }
    if kind == "authentication" {
        if d["state"] == "unauthenticated" {
            return titled(d, Some("Sign-in required"));
        }
        if d["success"] == false {
            return titled(d, Some("Sign-in failed"));
        }
    }
    let severity = d["severity"].as_str().or_else(|| d["level"].as_str());
    match (severity, d["status"].as_str()) {
        (Some("warning" | "error"), _)
        | (
            _,
            Some("failed" | "error" | "requires_action" | "Sign-in required" | "Sign-in failed"),
        ) => basic_description(d),
        _ => None,
    }
}

fn hook(d: &Value) -> Option<String> {
    let title = d["eventName"]
        .as_str()
        .or_else(|| d["hook_name"].as_str())
        .unwrap_or_default();
    let detail = [
        "statusMessage",
        "output",
        "stdout",
        "stderr",
        "message",
        "status",
        "outcome",
    ]
    .into_iter()
    .filter_map(|k| d[k].as_str())
    .find(|s| !s.is_empty())
    .unwrap_or_default();
    let entries = output(&d["entries"]);
    let text = [title, detail, &entries]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    (!text.is_empty()).then_some(text)
}

fn description(kind: &str, d: &Value) -> Option<String> {
    if matches!(kind, "session_info" | "integration" | "authentication") {
        return status_description(kind, d);
    }
    if let Some(text) = d.as_str() {
        return Some(text.into());
    }
    match kind {
        "plan" => return plan(d),
        "stream_gap" if !d["message"].is_string() => {
            return Some("Part of the activity stream was unavailable.".into());
        }
        "goal" if d["objective"].is_string() => return d["objective"].as_str().map(str::to_owned),
        "retry" => return retry(d),
        "hook" => return hook(d),
        "function_output" => return Some(output(&d["output"])),
        "cost" if d["amount"].is_number() => {
            return Some(format!("{} {}", d["amount"], output(&d["currency"])));
        }
        "rate_limits" if let Some(used) = d["utilization"].as_f64() => {
            return Some(format!("{:.0}% used", used * 100.0));
        }
        "notice" if let Some(err) = d["error"]["message"].as_str() => return Some(err.into()),
        "commands" => return command_names(d),
        "content" => return Some(output(d.get("content").unwrap_or(d))),
        "configuration" => return configuration(d),
        "structured_output" | "diff" => return Some(output(d.get("diff").unwrap_or(d))),
        "annotation" if !d["memoryCitation"].is_null() => {
            return Some(output(&d["memoryCitation"]));
        }
        "annotation" if !d["questions"].is_null() => return Some(output(&d["questions"])),
        "citation" => {
            return Some(output(
                d.get("citations")
                    .or_else(|| d.get("citation"))
                    .unwrap_or(d),
            ));
        }
        "reset" => return Some("Conversation reset".into()),
        "queue" => {
            let n = d["items"]
                .as_array()
                .or_else(|| d.as_array())
                .map(|a| a.len() as u64)
                .or_else(|| d["count"].as_u64())?;
            return Some(format!("{n} queued"));
        }
        _ => {}
    }
    basic_description(d)
}

fn basic_description(d: &Value) -> Option<String> {
    let read = |key: &str| d[key].as_str().filter(|s| !s.trim().is_empty());
    let detail = [
        "message",
        "description",
        "text",
        "detail",
        "summary",
        "content",
        "suggestion",
        "output",
        "reason",
        "currentModeId",
        "toModel",
        "status",
        "review",
        "decision_reason",
        "tool_name",
        "error",
        "path",
    ]
    .iter()
    .find_map(|key| read(key));
    titled(d, detail)
}

fn titled(d: &Value, detail: Option<&str>) -> Option<String> {
    let title = ["title", "name"]
        .into_iter()
        .find_map(|key| d[key].as_str().filter(|s| !s.trim().is_empty()));
    match (title, detail) {
        (Some(title), Some(detail)) if title != detail => Some(format!("{title} · {detail}")),
        _ => detail.or(title).map(str::to_owned),
    }
}

fn plan(d: &Value) -> Option<String> {
    if d["sessionUpdate"] == "plan_removed" {
        return Some(String::new());
    }
    if let Some(text) = d["plan"]["content"].as_str() {
        return Some(text.into());
    }
    let entries = [
        &d["entries"],
        &d["plan"]["entries"],
        &d["plan"],
        &d["input"]["todos"],
        &d["items"],
        &d["todos"],
    ]
    .into_iter()
    .find_map(Value::as_array);
    if let Some(entries) = entries {
        let lines = entries
            .iter()
            .filter_map(|entry| {
                let text = entry["step"]
                    .as_str()
                    .or_else(|| entry["content"].as_str())
                    .or_else(|| entry["text"].as_str())?;
                let mark = match entry["status"].as_str() {
                    Some("completed" | "done") => "✓",
                    Some("in_progress" | "inProgress") => "→",
                    _ => "○",
                };
                Some(format!("{mark} {text}"))
            })
            .collect::<Vec<_>>();
        if !lines.is_empty() {
            return Some(lines.join("\n\n"));
        }
    }
    d["text"].as_str().map(str::to_owned)
}

fn command_names(d: &Value) -> Option<String> {
    let list = d
        .get("availableCommands")
        .or_else(|| d.get("commands"))
        .unwrap_or(d)
        .as_array()?;
    Some(
        list.iter()
            .filter_map(|v| v.as_str().or_else(|| v["name"].as_str()))
            .map(|name| format!("/{}", name.trim_start_matches('/')))
            .collect::<Vec<_>>()
            .join(" · "),
    )
}

fn configuration(d: &Value) -> Option<String> {
    let Some(opts) = d["configOptions"].as_array() else {
        let values = ["model", "mode", "agent"]
            .into_iter()
            .filter_map(|name| d[name].as_str())
            .collect::<Vec<_>>();
        return (!values.is_empty()).then(|| values.join(" · "));
    };
    Some(
        opts.iter()
            .filter_map(|v| {
                let label = v["name"].as_str().or_else(|| v["id"].as_str())?;
                Some(format!("{label}: {}", output(&v["currentValue"])))
            })
            .collect::<Vec<_>>()
            .join("\n\n"),
    )
}

pub(super) fn image(id: &str, v: &Value) -> Option<UiNode> {
    let v = v.get("content").filter(|c| c.is_object()).unwrap_or(v);
    if v["type"] != "image" {
        return None;
    }
    let source = v.get("source").or_else(|| v.get("attachment")).unwrap_or(v);
    let mime = source["mimeType"]
        .as_str()
        .or_else(|| source["media_type"].as_str())?;
    let data = source["data"]
        .as_str()
        .or_else(|| source["source"]["data"].as_str())?;
    Some(UiNode::Image {
        id: id.into(),
        source: ImageSourceSpec::Base64 {
            mime_type: mime.into(),
            data_base64: data.into(),
        },
        width: None,
        height: Some(240),
        radius: Some(8),
        fit: ImageFit::Contain,
        alt: Some("Agent image".into()),
        lightbox: true,
    })
}

pub(super) fn output(v: &Value) -> String {
    if let Some(s) = v.as_str() {
        return s.into();
    }
    if v.is_null() {
        return String::new();
    }
    if let Some(items) = v.as_array() {
        return items
            .iter()
            .map(output)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
    }
    match v["type"].as_str() {
        Some("image" | "audio") => return v["mimeType"].as_str().unwrap_or("Media").to_owned(),
        Some("diff") => {
            return format!(
                "{}\n- {}\n+ {}",
                v["path"].as_str().unwrap_or_default(),
                v["oldText"].as_str().unwrap_or_default(),
                v["newText"].as_str().unwrap_or_default()
            );
        }
        Some("resource") => return output(&v["resource"]),
        _ => {}
    }
    if let Some(diff) = v["diff"].as_str() {
        return format!("{}\n{diff}", v["path"].as_str().unwrap_or_default());
    }
    if !v["content"].is_null()
        && (!v["content"].as_array().is_some_and(Vec::is_empty) || v["structuredContent"].is_null())
    {
        return output(&v["content"]);
    }
    if !v["structuredContent"].is_null() {
        return output(&v["structuredContent"]);
    }
    if let Some(text) = v["text"]
        .as_str()
        .or_else(|| v["message"].as_str())
        .or_else(|| v["uri"].as_str())
    {
        return text.into();
    }
    serde_json::to_string_pretty(v).unwrap_or_default()
}

pub(super) fn result(v: &Value) -> ToolResult {
    let content = [
        &v["content"],
        &v["output"],
        &v["changes"],
        &v["state"]["outputText"],
    ]
    .into_iter()
    .find(|v| !v.is_null() && !v.as_array().is_some_and(Vec::is_empty))
    .unwrap_or(&Value::Null);
    ToolResult {
        ok: v["ok"].as_bool(),
        stopped: v["status"] == "cancelled",
        summary: v["status"].as_str().unwrap_or_default().into(),
        exit_code: v["exit_code"].as_i64().and_then(|n| i32::try_from(n).ok()),
        output: output(content),
        ..Default::default()
    }
}
