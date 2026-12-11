use super::{SessionEvent, ToolResult, event_call_id, is_ok, tool_name};
use crate::manifest::SERVICE;
use crate::nodes::{self, Action};
use nacho_contracts::ui::{ButtonVariant, DiffLine, DiffLineKind, NodeStyle, TextSize, UiNode, UiTone};
use serde_json::json;
use std::collections::BTreeMap;

pub(super) fn preview(event: &SessionEvent, results: &BTreeMap<String, ToolResult>) -> Option<UiNode> {
    let id = event_call_id(event);
    let result = results.get(id).filter(|r| is_ok(r))?;
    if result.additions == 0 && result.deletions == 0 {
        return None;
    }
    let args = &event.payload["arguments"];
    let path = result.file_path.as_deref().or_else(|| args["path"].as_str())?;
    let lines = match tool_name(event).as_str() {
        "edit_file" => changed_lines(args["old_text"].as_str()?, args["new_text"].as_str()?),
        "write_file" if result.deletions == 0 => {
            let content = args["content"].as_str()?;
            if content.lines().count() != result.additions as usize {
                return None;
            }
            changed_lines("", content)
        }
        _ => return None,
    };
    let mut children = vec![UiNode::DiffView {
        path: path.into(),
        additions: result.additions,
        deletions: result.deletions,
        lines: lines.into_iter().take(16).collect(),
    }];
    let mut actions = vec![];
    if result.additions.saturating_add(result.deletions) > 16 {
        actions.push(nodes::text("Preview truncated", TextSize::Xs, UiTone::Muted));
    }
    actions.push(
        Action::new(&format!("open-patch-{id}"), SERVICE, "open_file")
            .label("Open file")
            .icon("arrow-up-right")
            .variant(ButtonVariant::Ghost)
            .payload(json!({"path":path}))
            .build(),
    );
    children.push(nodes::row(6, actions));
    Some(nodes::boxed(
        NodeStyle {
            gap: Some(4),
            ..Default::default()
        },
        children,
    ))
}

fn changed_lines(old: &str, new: &str) -> Vec<DiffLine> {
    let prefix = old.lines().zip(new.lines()).take_while(|(a, b)| a == b).count();
    let old: Vec<_> = old.lines().skip(prefix).collect();
    let new: Vec<_> = new.lines().skip(prefix).collect();
    let suffix = old
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let mut lines = Vec::new();
    for (source, kind) in [(old, DiffLineKind::Remove), (new, DiffLineKind::Add)] {
        lines.extend(
            source
                .iter()
                .take(source.len() - suffix)
                .take(16)
                .map(|text| DiffLine {
                    kind,
                    line_no: None,
                    text: (*text).to_owned(),
                }),
        );
    }
    lines
}
