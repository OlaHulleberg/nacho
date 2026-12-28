use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use crate::turn::{self, Events};

#[derive(Default)]
pub struct Transcript {
    order: Vec<String>,
    parts: HashMap<String, String>,
    sealed: HashMap<String, (usize, usize)>,
    calls: HashMap<String, Value>,
    finished: HashSet<String>,
    outputs: HashMap<String, String>,
    segments: Vec<Segment>,
}

struct Segment {
    id: String,
    parts: Vec<String>,
}

impl Transcript {
    pub fn has_output(&self) -> bool {
        !self.segments.is_empty() || !self.parts.is_empty()
    }

    pub fn reset(&mut self, tx: &Events) {
        self.settle(tx, "cancelled");
        *self = Self::default();
        self.replace(tx);
    }

    pub fn text(&self) -> String {
        self.order
            .iter()
            .filter_map(|k| self.parts.get(k))
            .map(String::as_str)
            .collect()
    }

    pub fn delta(&mut self, tx: &Events, id: &str, text: &str) {
        if text.is_empty() || self.sealed.contains_key(id) {
            return;
        }
        if !self.parts.contains_key(id) {
            self.order.push(id.to_owned());
        }
        self.parts.entry(id.to_owned()).or_default().push_str(text);
        if self.order.last().is_some_and(|last| last == id) {
            let _ = tx.send(json!({"type":"delta","text":text,"item_id":id}));
        } else {
            self.replace(tx);
        }
    }

    pub fn snapshot(&mut self, tx: &Events, id: &str, text: &str) {
        if self.revise(tx, id, text) {
            return;
        }
        let previous = self.parts.get(id).map_or("", String::as_str);
        if let Some(suffix) = text.strip_prefix(previous) {
            self.delta(tx, id, suffix);
        } else {
            self.parts.insert(id.to_owned(), text.to_owned());
            self.replace(tx);
        }
    }

    fn replace(&self, tx: &Events) {
        let _ = tx.send(json!({"type":"assistant_snapshot","text":self.text()}));
    }

    pub fn flush(&mut self, tx: &Events) {
        let text = self.text();
        let keys = std::mem::take(&mut self.order);
        let Some(id) = keys.first().cloned() else {
            return;
        };
        if text.trim().is_empty() {
            self.parts.clear();
            self.replace(tx);
            return;
        }
        let mut parts = Vec::with_capacity(keys.len());
        for key in keys {
            parts.push(self.parts.remove(&key).unwrap_or_default());
            self.sealed
                .insert(key, (self.segments.len(), parts.len() - 1));
        }
        let _ = tx.send(json!({"type":"assistant_segment","segment_id":id,"text":text}));
        self.segments.push(Segment { id, parts });
    }

    fn revise(&mut self, tx: &Events, id: &str, text: &str) -> bool {
        let Some((index, part)) = self.sealed.get(id) else {
            return false;
        };
        let segment = &mut self.segments[*index];
        if segment.parts[*part] != text {
            text.clone_into(&mut segment.parts[*part]);
            turn::activity(
                tx,
                "segment_revision",
                &json!({"segment_id":segment.id,"text":segment.parts.concat()}),
            );
        }
        true
    }

    pub fn discard(&mut self, tx: &Events, id: &str) {
        if !self.revise(tx, id, "") && self.parts.remove(id).is_some() {
            self.order.retain(|key| key != id);
            self.replace(tx);
        }
    }

    pub fn restart_part(&mut self, id: &str) {
        self.sealed.remove(id);
    }

    pub fn result(&self, complete: Option<&str>) -> String {
        let tail = self.text();
        let Some(complete) = complete.filter(|s| !s.is_empty()) else {
            return tail;
        };
        let last = self.order.last().and_then(|key| self.parts.get(key));
        if complete == tail || last.is_some_and(|part| part == complete) {
            return tail;
        }
        if self.segments.is_empty() {
            return complete.to_owned();
        }
        let prefix: String = self
            .segments
            .iter()
            .flat_map(|s| s.parts.iter().map(String::as_str))
            .collect();
        if complete == prefix || complete == format!("{prefix}{tail}") {
            return tail;
        }
        complete.to_owned()
    }

    fn progress<'a>(&mut self, id: &str, patch: &'a Value) -> Option<(&'static str, &'a str)> {
        if let Some(text) = patch["output_delta"].as_str() {
            self.outputs.entry(id.into()).or_default().push_str(text);
            return Some(("output_delta", text));
        }
        let text = patch["output_snapshot"].as_str()?;
        let old = self.outputs.entry(id.into()).or_default();
        if let Some(delta) = text.strip_prefix(old.as_str()) {
            old.push_str(delta);
            (!delta.is_empty()).then_some(("output_delta", delta))
        } else {
            text.clone_into(old);
            Some(("output_snapshot", text))
        }
    }

    pub fn tool(&mut self, tx: &Events, id: &str, patch: Value) {
        if id.is_empty() {
            turn::activity(tx, "unidentified_tool", &patch);
            return;
        }
        if self.finished.contains(id) {
            return;
        }
        let first = !self.calls.contains_key(id);
        if first && patch.get("parent_id").is_none_or(Value::is_null) {
            self.flush(tx);
        }
        let progress = self.progress(id, &patch);
        let state = self
            .calls
            .entry(id.into())
            .or_insert_with(|| json!({"call_id":id}));
        let mut changed = false;
        if let Some(fields) = patch.as_object() {
            for (key, val) in fields {
                if matches!(key.as_str(), "output_delta" | "output_snapshot") {
                    continue;
                }
                if (!val.is_null() || matches!(key.as_str(), "raw_input" | "raw_output"))
                    && state.get(key) != Some(val)
                {
                    state[key] = val.clone();
                    changed = true;
                }
            }
        }
        let terminal = matches!(
            state["status"].as_str(),
            Some("completed" | "failed" | "cancelled" | "skipped" | "declined")
        );
        if first {
            start_tool(tx, state, terminal);
        }
        if !terminal && let Some((field, text)) = progress {
            let mut update = state.clone();
            update[field] = json!(text);
            send_tool(tx, &update, "tool_update");
        } else if !first && !terminal && changed {
            send_tool(tx, state, "tool_update");
        }
        if terminal {
            if let Some(text) = self.outputs.remove(id)
                && state["output"].is_null()
            {
                state["output"] = Value::String(text);
            }
            state["ok"] = json!(state["status"] == "completed");
            send_tool(tx, state, "tool_result");
            self.calls.remove(id);
            self.finished.insert(id.to_owned());
        }
    }

    pub fn settle(&mut self, tx: &Events, state: &str) {
        for id in self.calls.keys().cloned().collect::<Vec<_>>() {
            self.tool(tx, &id, json!({"status":state}));
        }
    }
}

fn start_tool(tx: &Events, state: &Value, terminal: bool) {
    if !terminal {
        return send_tool(tx, state, "tool_call");
    }
    let mut start = json!({"status":"in_progress"});
    for key in [
        "tool",
        "name",
        "arguments",
        "raw_input",
        "parent_id",
        "call_id",
        "kind",
        "server",
        "metadata",
        "entry_id",
        "locations",
    ] {
        if let Some(v) = state.get(key) {
            start[key] = v.clone();
        }
    }
    send_tool(tx, &start, "tool_call");
}

fn send_tool(tx: &Events, state: &Value, kind: &str) {
    let mut frame = state.clone();
    if let Some(fields) = frame.as_object_mut() {
        if let Some(raw) = fields.remove("raw_input") {
            fields.insert("arguments".into(), raw);
        }
        if let Some(raw) = fields.remove("raw_output") {
            fields.insert("output".into(), raw);
        }
    }
    if frame["tool"].is_null() && frame["name"].is_string() {
        frame["tool"] = frame["name"].clone();
    }
    if frame["output"].is_null()
        && frame["content"].is_array()
        && frame["content"][0]["type"] != "image"
    {
        frame["output"] = frame["content"].clone();
    }
    if kind == "tool_result" && frame["result"].is_null() {
        frame["result"] = compat_result(&frame);
    }
    frame["type"] = json!(kind);
    let _ = tx.send(frame);
}

fn compat_result(frame: &Value) -> Value {
    let mut result = json!({"ok": frame["ok"]});
    if let Some(code) = frame["exit_code"].as_i64() {
        result["exit_code"] = json!(code);
    }
    if frame["ok"] == false
        && let Some(detail) = ["error", "failure", "output", "content"]
            .iter()
            .map(|key| &frame[*key])
            .find(|v| !v.is_null() && *v != "")
    {
        let text = detail["message"].as_str().or_else(|| detail.as_str());
        result["output"] = Value::String(text.map_or_else(|| detail.to_string(), str::to_owned));
    }
    if let Some(summary) = compat_summary(frame) {
        result["summary"] = json!(summary);
    }
    result
}

fn compat_summary(frame: &Value) -> Option<String> {
    if frame["status"].as_str().is_some_and(|s| matches!(s, "failed" | "declined" | "cancelled")) {
        return frame["status"].as_str().map(str::to_owned);
    }
    if frame["kind"] != "webSearch" {
        return None;
    }
    let args = &frame["arguments"];
    if let Some(pattern) = args["pattern"].as_str().filter(|s| !s.is_empty()) {
        return Some(format!("Found \"{pattern}\""));
    }
    if let Some(url) = args["url"].as_str().filter(|s| !s.is_empty()) {
        let trimmed = url.split_once("://").map_or(url, |(_, rest)| rest);
        return Some(trimmed.split(['?', '#']).next().unwrap_or(trimmed).to_owned());
    }
    let count = frame["output"].as_array().map_or(0, Vec::len);
    match count {
        0 => None,
        1 => Some("1 result".to_owned()),
        total => Some(format!("{total} results")),
    }
}
