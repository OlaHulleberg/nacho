use serde_json::{Value, json};

use crate::transcript::Transcript;
use crate::turn::{self, Events, Reply};

#[derive(Default)]
pub struct AcpEvents {
    pub tree: SessionTree,
    transcript: Transcript,
    compactions: crate::compaction::Updates,
    usage: Value,
    token_baseline: Value,
    cost: Option<f64>,
    used: Option<u64>,
    window: Option<u64>,
    pub options: Option<Vec<Value>>,
    pub baseline: Option<f64>,
}

pub fn belongs(frame: &Value, session: &str) -> bool {
    let params = &frame["params"];
    [
        &params["sessionId"],
        &params["rootSessionId"],
        &params["scope"]["sessionId"],
    ]
    .into_iter()
    .filter_map(Value::as_str)
    .all(|id| id == session)
}

#[derive(Default)]
pub struct SessionTree {
    root: String,
    children: std::collections::HashMap<String, (String, Value)>,
}

impl SessionTree {
    fn bind(&mut self, root: &str) {
        if root != self.root {
            root.clone_into(&mut self.root);
            self.children.clear();
        }
    }

    pub fn owns(&self, frame: &Value, root: &str) -> bool {
        if belongs(frame, root) {
            return true;
        }
        let p = &frame["params"];
        if self.root != root || p["rootSessionId"].as_str().is_some_and(|id| id != root) {
            return false;
        }
        let Some(session) = p["sessionId"]
            .as_str()
            .or_else(|| p["scope"]["sessionId"].as_str())
        else {
            return false;
        };
        self.children.contains_key(session)
            && p["scope"]["sessionId"]
                .as_str()
                .is_none_or(|id| id == session)
    }

    fn associate(&mut self, tx: &Events, parent: &str, update: &Value) {
        let Some(id) = update["sessionId"].as_str().filter(|s| !s.is_empty()) else {
            return;
        };
        if id == self.root || id == parent {
            return;
        }
        let (owner, record) = self
            .children
            .entry(id.into())
            .or_insert_with(|| (parent.into(), json!({})));
        if parent != owner {
            return;
        }
        if let Some(fields) = update.as_object() {
            for (key, value) in fields {
                record[key] = value.clone();
            }
        }
        turn::activity(tx, "subagent", record);
    }
}

pub fn preflight(frame: &Value) -> bool {
    !matches!(
        frame["params"]["update"]["sessionUpdate"].as_str(),
        Some(
            "agent_message_chunk"
                | "user_message_chunk"
                | "agent_thought_chunk"
                | "tool_call"
                | "tool_call_update"
                | "session_message"
                | "session_message_chunk"
                | "compaction_summary_chunk"
        )
    )
}

impl AcpEvents {
    pub fn take_turn(&mut self) -> Self {
        let mut turn = std::mem::take(self);
        self.tree = std::mem::take(&mut turn.tree);
        turn
    }

    pub fn observe(&mut self, tx: &Events, session: &str, frame: &Value) {
        self.tree.bind(session);
        if !self.tree.owns(frame, session) {
            return;
        }
        let params = &frame["params"];
        let source = params["sessionId"].as_str().unwrap_or(session);
        match frame["method"].as_str() {
            Some("session/update") if params["update"]["sessionUpdate"] == "subagent_update" => {
                self.tree.associate(tx, source, &params["update"])
            }
            Some("session/update") if source != session => self.child(
                tx,
                &json!({"childSessionId":source,"update":params["update"]}),
            ),
            Some("session/update") => self.update(tx, &params["update"]),
            Some("opencode/session/child_update") => self.child(tx, params),
            Some("_session/retrying") => turn::activity(tx, "retry", params),
            Some("_config/changed") => turn::activity(tx, "configuration", params),
            Some(
                "_voice/transcriptionDelta"
                | "_voice/narrationPrep"
                | "_voice/narrationDone"
                | "_voice/narrationError",
            ) => {}
            Some("auth/status_update") => {
                turn::activity(tx, "authentication", &json!({"state":params["state"]}))
            }
            Some("elicitation/complete") => turn::activity(tx, "elicitation_complete", params),
            Some("$/cancel_request") => turn::activity(tx, "request_cancelled", params),
            Some(name) => turn::unknown(tx, name),
            None => {}
        }
    }

    fn child(&mut self, tx: &Events, params: &Value) {
        let update = &params["update"];
        if matches!(
            update["sessionUpdate"].as_str(),
            Some("tool_call" | "tool_call_update")
        ) {
            self.tool(tx, update, &params["childSessionId"]);
        } else if matches!(
            update["sessionUpdate"].as_str(),
            Some("session_message" | "session_message_chunk")
        ) {
            let mut data = update.clone();
            data["owner"] = params["childSessionId"].clone();
            turn::activity(tx, "session_message", &data);
        } else {
            turn::activity(tx, "subagent", params);
        }
    }

    fn update(&mut self, tx: &Events, u: &Value) {
        let child = &u["_meta"]["opencode/child-session"];
        if !child.is_null() {
            return self.child(
                tx,
                &json!({"childSessionId":child["id"],"parentSessionId":child["parentID"],
                "title":child["title"],"depth":child["depth"],"update":u}),
            );
        }
        match u["sessionUpdate"].as_str().unwrap_or_default() {
            "agent_message_chunk" => self.message(tx, u),
            "agent_thought_chunk" => thought(tx, u),
            "tool_call" | "tool_call_update" => self.tool(tx, u, &Value::Null),
            "usage_update" => self.usage_update(tx, u),
            "config_option_update" => {
                self.options = u["configOptions"].as_array().cloned();
                turn::activity(tx, "configuration", u);
            }
            "user_message_chunk" => turn::activity(tx, "input", &json!({"id":u["messageId"]})),
            "plan" | "plan_update" | "plan_removed" => turn::activity(tx, "plan", u),
            "available_commands_update" => turn::activity(tx, "commands", u),
            "current_mode_update" => turn::activity(tx, "mode", u),
            "session_info_update" => info(tx, u),
            "notice" => turn::activity(tx, "notice", u),
            "compaction_update" | "compaction_summary_chunk" => {
                if let Some(phase) = self.compactions.observe(u) {
                    self.transcript.flush(tx);
                    if phase == crate::compaction::Phase::Completed {
                        self.used = None;
                    }
                    phase.emit(tx);
                }
            }
            "subagent_update" => turn::activity(tx, "subagent", u),
            "session_message" | "session_message_chunk" => turn::activity(tx, "session_message", u),
            name => turn::unknown(tx, name),
        }
    }

    fn message(&mut self, tx: &Events, u: &Value) {
        let content = &u["content"];
        if matches!(content["type"].as_str(), None | Some("text"))
            && let Some(text) = content["text"].as_str()
        {
            let id = u["messageId"].as_str().unwrap_or("legacy");
            self.transcript.restart_part(id);
            self.transcript.delta(tx, id, text);
            if !content["annotations"].is_null() || !u["_meta"].is_null() {
                turn::activity(
                    tx,
                    "annotation",
                    &json!({"messageId":id,
                    "annotations":content["annotations"],"origin":u["_meta"]}),
                );
            }
        } else {
            turn::activity(tx, "content", u);
        }
    }

    fn tool(&mut self, tx: &Events, u: &Value, parent: &Value) {
        let id = u["toolCallId"].as_str().unwrap_or_default();
        let key = match parent.as_str() {
            Some(child) if !id.starts_with(&format!("{child}:")) => format!("{child}:{id}"),
            _ => id.to_owned(),
        };
        let mut patch = json!({
            "tool":u["title"],"name":u["name"],"content":u["content"],"locations":u["locations"],
            "status":u["status"],"kind":u["kind"],"parent_id":parent,"metadata":u["_meta"]
        });
        for (field, raw) in [("rawInput", "raw_input"), ("rawOutput", "raw_output")] {
            if let Some(value) = u.get(field) {
                patch[raw] = value.clone();
            }
        }
        self.transcript.tool(tx, &key, patch);
    }

    fn usage_update(&mut self, tx: &Events, u: &Value) {
        let previous = (self.used, self.window);
        self.used = u["used"].as_u64().or(self.used);
        self.window = u["size"].as_u64().or(self.window);
        if let Some(used) = self.used
            && previous != (self.used, self.window)
        {
            turn::context(tx, used, self.window);
        }
        if u["cost"]["currency"]
            .as_str()
            .unwrap_or("USD")
            .eq_ignore_ascii_case("USD")
        {
            self.cost = u["cost"]["amount"].as_f64().or(self.cost);
        } else {
            turn::activity(tx, "cost", &u["cost"]);
        }
        if u["_meta"].is_object() {
            self.usage = u["_meta"].clone();
        }
    }

    pub fn baseline(&mut self) {
        self.baseline = self.cost;
        self.token_baseline = heartbeat(&self.usage);
        self.usage = Value::Null;
    }

    pub fn failure(self, tx: &Events, session: &str, msg: String) -> crate::turn::Outcome {
        let has_output = self.transcript.has_output() || self.cost.is_some();
        let reply = self.finish(tx, session, &json!({"error":{"message":msg}}));
        if has_output { Ok(reply) } else { Err(msg) }
    }

    pub fn finish(mut self, tx: &Events, session: &str, response: &Value) -> Reply {
        let result = &response["result"];
        self.emit_usage(tx, session, &result["usage"]);
        if let Some(retry) = result["_meta"].get("opencode/retry") {
            turn::activity(tx, "retry", retry);
        }
        let text = self.transcript.text();
        let reply = if let Some(error) = response.get("error") {
            let msg = error["message"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| error.to_string());
            Reply::stopped(text, "failed", &msg).with_retry(error["data"]["retryable"] == true)
        } else {
            Reply::from_reason(
                text,
                result["stopReason"]
                    .as_str()
                    .unwrap_or("missing stopReason"),
            )
        };
        self.transcript.settle(tx, "cancelled");
        reply
    }

    fn emit_usage(&self, tx: &Events, session: &str, result: &Value) {
        let usage = if result.is_object() {
            result
        } else {
            &self.usage
        };
        if !usage.is_object() && self.cost.is_none() && self.used.is_none() && self.window.is_none()
        {
            return;
        }
        let read = |keys: &[&str]| keys.iter().find_map(|k| usage[*k].as_u64()).unwrap_or(0);
        let input = read(&["inputTokens", "input_tokens"]);
        let output = read(&["outputTokens", "output_tokens"]);
        let cached = read(&[
            "cachedReadTokens",
            "cached_read_tokens",
            "cachedInputTokens",
        ]);
        let writes = read(&[
            "cachedWriteTokens",
            "cached_write_tokens",
            "cacheWriteTokens",
        ]);
        let reasoning = read(&["thoughtTokens", "thought_tokens", "reasoningTokens"]);
        let total = read(&["totalTokens", "total_tokens"]);
        let exclusive = total > input.saturating_add(output).saturating_add(reasoning);
        let mut frame = json!({
            "input_tokens":if exclusive {input.saturating_add(cached).saturating_add(writes)} else {input},
            "cached_input_tokens":cached, "cache_write_tokens":writes, "output_tokens":output,
            "reasoning_tokens":reasoning
        });
        let snapshot = heartbeat(&self.usage);
        if snapshot.is_object() && !result.is_object() {
            frame = snapshot;
            frame["token_scope"] = json!("session");
            frame["token_baseline"] = self.token_baseline.clone();
        } else if snapshot.is_object() {
            frame["token_checkpoint"] = snapshot;
        }
        frame["type"] = json!("usage");
        frame["external_session_id"] = json!(session);
        frame["cost_scope"] = json!("session");
        frame["reported_cost_usd"] = json!(self.cost);
        frame["cost_baseline"] = json!(self.baseline);
        frame["context_used"] = json!(self.used);
        frame["context_window"] = json!(self.window);
        let _ = tx.send(frame);
    }
}

fn heartbeat(meta: &Value) -> Value {
    if !meta["promptTokens"].is_number() || !meta["completionTokens"].is_number() {
        return Value::Null;
    }
    json!({"input_tokens":meta["promptTokens"],"output_tokens":meta["completionTokens"],
        "cached_input_tokens":meta["cachedTokens"]})
}

fn thought(tx: &Events, u: &Value) {
    if let Some(text) = u["content"]["text"].as_str() {
        let _ = tx.send(
            json!({"type":"thinking","detail":text,"item_id":u["messageId"],"kind":"summary"}),
        );
    } else {
        turn::activity(tx, "thought_content", u);
    }
}

fn info(tx: &Events, u: &Value) {
    for (key, kind) in [
        ("opencode/retry", "retry"),
        ("opencode/goal", "goal"),
        ("opencode/compaction", "compaction"),
    ] {
        if let Some(data) = u["_meta"].get(key) {
            turn::activity(tx, kind, data);
        }
    }
    turn::activity(tx, "session_info", u);
}
