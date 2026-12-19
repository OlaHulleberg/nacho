use nacho_contracts::exec::ExecStreams;
use nacho_contracts::session::SessionEvent;
use nacho_contracts::ui::{Axis, Justify, NodeStyle, UiNode, UiPatchOp, UiTone, apply_patch_op};

use super::tool_icons::{self, Icon};
use super::{History, ToolResult, arg_str, event_call_id, is_ok, tools};
use crate::nodes;

pub(super) fn is_exec(name: &str) -> bool {
    matches!(name, "run_command" | "code_exec")
}

pub(super) fn card_id(event: &SessionEvent) -> String {
    format!(
        "tool-{}-{}-{}",
        event.session_id,
        event.seq,
        event_call_id(event)
    )
}

fn language<'a>(event: &'a SessionEvent, name: &str) -> &'a str {
    if name == "run_command" {
        return "shell";
    }
    arg_str(event, "language")
        .or_else(|| event.payload["language"].as_str())
        .unwrap_or("nacho-script")
}

fn is_shell(language: &str) -> bool {
    matches!(language, "shell" | "sh" | "bash" | "zsh")
}

pub(super) fn header(event: &SessionEvent, name: &str) -> (Icon, String) {
    let icon = if is_shell(language(event, name)) {
        tool_icons::SHELL
    } else {
        tool_icons::CODE
    };
    let title = match arg_str(event, "description") {
        Some(description) => description.to_owned(),
        None => tools::compact_snippet(source(event).unwrap_or("No input").trim(), 96),
    };
    (icon, title)
}

pub(super) fn subtitle(result: &ToolResult) -> Option<String> {
    let tier = result.backend_used.as_deref().and_then(backend_tier);
    match (
        tier,
        result.exit_code.filter(|&code| code != 0 && !is_ok(result)),
    ) {
        (Some(label), Some(code)) => Some(format!("{label} · exit {code}")),
        (None, Some(code)) => Some(format!("exit {code}")),
        (label, None) => label.map(str::to_owned),
    }
}

fn backend_tier(backend: &str) -> Option<&'static str> {
    let lower = backend.to_ascii_lowercase();
    if lower.contains("container") {
        Some("container")
    } else if lower.contains("shell") || lower.contains("isolate") {
        Some("isolate")
    } else if lower.contains("wasm") {
        Some("wasm")
    } else {
        None
    }
}

fn source(event: &SessionEvent) -> Option<&str> {
    let args = &event.payload["arguments"];
    [
        &args["command"],
        &args["code"],
        &event.payload["code"],
        args,
    ]
    .into_iter()
    .filter_map(|value| value.as_str())
    .find(|value| !value.trim().is_empty())
}

fn input(event: &SessionEvent, name: &str) -> Vec<UiNode> {
    let Some(code) = source(event) else {
        return tools::call_input(event);
    };
    let language = language(event, name);
    let value = if is_shell(language) {
        format!("$ {code}")
    } else {
        code.to_owned()
    };
    vec![UiNode::Code {
        language: Some(language.to_owned()),
        value,
    }]
}

pub(super) fn body(event: &SessionEvent, name: &str, result: Option<&ToolResult>) -> Vec<UiNode> {
    let mut children = vec![nodes::boxed(NodeStyle::default(), input(event, name))];
    if let Some(result) = result {
        children.extend(tools::output(result));
        let (status, tone) = if result.stopped {
            ("Stopped", UiTone::Muted)
        } else if is_ok(result) {
            ("Success", UiTone::Success)
        } else {
            ("Failed", UiTone::Danger)
        };
        children.push(nodes::boxed(
            NodeStyle {
                axis: Axis::Horizontal,
                justify: Some(Justify::End),
                ..Default::default()
            },
            vec![nodes::badge(status, tone)],
        ));
    }
    children
}

impl History {
    pub(crate) fn exec_target(&self, call_id: Option<&str>) -> Option<&str> {
        match call_id {
            Some(id) => self.exec_targets.get(id),
            None if self.exec_targets.len() == 1 => self.exec_targets.values().next(),
            None => None,
        }
        .map(String::as_str)
    }

    pub(crate) fn with_output(&self, streams: &ExecStreams) -> Vec<UiNode> {
        let mut nodes = self.nodes.clone();
        for draft in streams.iter().filter(|draft| !draft.text.is_empty()) {
            let Some(id) = self.exec_target(draft.call_id.as_deref()) else {
                continue;
            };
            let patch = UiPatchOp::SetCollapsibleCode {
                id: id.to_owned(),
                value: draft.text.clone(),
                append: false,
            };
            nodes
                .iter_mut()
                .rev()
                .any(|node| apply_patch_op(node, &patch));
        }
        nodes
    }
}
