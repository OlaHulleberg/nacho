use super::{Block, Kind, Row, SessionEvent, Value, field, preview};
use std::collections::HashMap;

#[derive(Clone, Copy)]
pub(super) enum State<'a> {
    Running,
    Waiting(&'a Value),
    Result(&'a Value),
    Stopped,
    Failed,
}

pub(super) fn index(events: &[SessionEvent]) -> Vec<Option<State<'_>>> {
    let mut slots = vec![None; events.len()];
    let mut open = HashMap::new();
    for (i, event) in events.iter().enumerate() {
        let payload = &event.payload;
        let id = field(payload, "call_id").unwrap_or_default();
        match event.kind.as_str() {
            "tool_call" => {
                let slot = *open.entry(id).or_insert(i);
                slots[slot].get_or_insert(State::Running);
            }
            "tool_pending" => {
                let slot = *open.entry(id).or_insert(i);
                slots[slot] = Some(State::Waiting(payload));
            }
            "tool_result" => {
                let slot = open.remove(id).unwrap_or(i);
                slots[slot] = Some(State::Result(payload));
            }
            "user_message" | "cancelled" | "error" | "empty_response" => {
                let end = if event.kind == "error" {
                    State::Failed
                } else {
                    State::Stopped
                };
                for (_, slot) in open.drain() {
                    slots[slot] = Some(end);
                }
            }
            _ => {}
        }
    }
    slots
}

pub(super) fn card(call: &Value, state: State<'_>) -> Row {
    let args = &call["arguments"];
    let name = field(call, "name")
        .or_else(|| field(call, "tool"))
        .unwrap_or("Tool");
    let (kind, label) = match state {
        State::Running => (Kind::Pending, "Running"),
        State::Waiting(_) => (Kind::Pending, "Awaiting approval"),
        State::Result(payload) if succeeded(payload) => (Kind::Tool, "Done"),
        State::Failed | State::Result(_) => (Kind::Failure, "Failed"),
        State::Stopped => (Kind::Note, "Stopped"),
    };
    let mut row = Row::new(kind, format!("{} · {label}", preview(name, 96, 1)));
    let target = ["path", "description", "title", "query", "task"]
        .into_iter()
        .find_map(|key| field(args, key));
    if let Some(target) = target {
        row.note(target);
    }
    if let Some(block) = input(call, args) {
        row.blocks.push(block);
    }
    match state {
        State::Waiting(payload) => row.note(field(payload, "summary").unwrap_or_default()),
        State::Result(payload) => output(&mut row, result(payload), target),
        _ => {}
    }
    row
}

fn result(payload: &Value) -> &Value {
    payload.get("result").unwrap_or(payload)
}

fn succeeded(payload: &Value) -> bool {
    let result = result(payload);
    result["ok"]
        .as_bool()
        .or_else(|| payload["ok"].as_bool())
        .unwrap_or_else(|| result["exit_code"].as_i64().is_none_or(|code| code == 0))
}

fn input(call: &Value, args: &Value) -> Option<Block> {
    if let (Some(old), Some(new)) = (args["old_text"].as_str(), args["new_text"].as_str()) {
        let diff = [("-", old), ("+", new)]
            .into_iter()
            .flat_map(|(prefix, text)| {
                let text = preview(text, 512, 5);
                text.lines()
                    .map(|line| format!("{prefix} {line}"))
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        return Some(Block::Code {
            language: "diff".into(),
            text: diff,
        });
    }
    if let Some(patch) = field(args, "patch") {
        return Some(Block::code("diff", patch));
    }
    if let Some(command) = field(args, "command") {
        return Some(Block::code("shell", command));
    }
    let code = field(args, "code")
        .or_else(|| field(call, "code"))
        .or_else(|| field(args, "content").filter(|_| field(args, "path").is_some()))
        .or_else(|| args.as_str())?;
    let language = field(args, "language")
        .or_else(|| field(call, "language"))
        .unwrap_or_default();
    Some(Block::code(language, code))
}

fn output(row: &mut Row, result: &Value, target: Option<&str>) {
    if let Some(path) = field(result, "file_path").filter(|s| Some(*s) != target) {
        row.note(path);
    }
    let added = result["additions"].as_u64().unwrap_or_default();
    let removed = result["deletions"].as_u64().unwrap_or_default();
    if added > 0 || removed > 0 {
        row.title.push_str(&format!(" · +{added} −{removed}"));
    }
    if let Some(code) = result["exit_code"].as_i64().filter(|&v| v != 0) {
        row.title.push_str(&format!(" · Exit {code}"));
    }
    let summary = field(result, "summary").or_else(|| field(result, "error"));
    if let Some(text) = summary.filter(|s| Some(*s) != target) {
        row.note(text);
    }
    if let Some(diff) = field(result, "diff") {
        row.blocks.push(Block::code("diff", diff));
    }
    let output = field(result, "output").or_else(|| result.as_str());
    let stdout = field(result, "stdout").filter(|text| Some(*text) != output);
    for text in [output, stdout, field(result, "stderr")]
        .into_iter()
        .flatten()
    {
        if Some(text) != summary {
            row.blocks.push(Block::code("", text));
        }
    }
}
