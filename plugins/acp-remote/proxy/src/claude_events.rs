use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use crate::transcript::Transcript;
use crate::turn::{self, Events, Reply};

#[derive(Default)]
pub struct ClaudeEvents {
    transcript: Transcript,
    boundaries: crate::compaction::Boundaries,
    messages: HashMap<String, String>,
    blocks: HashMap<String, Value>,
    indices: HashMap<String, Vec<u64>>,
    json: HashMap<String, String>,
    thoughts: HashSet<String>,
    seen: HashSet<String>,
    keys: HashMap<String, Vec<String>>,
    serial: u64,
    used: Option<u64>,
    error: Option<String>,
    stop: Option<String>,
    reset: bool,
}

impl ClaudeEvents {
    pub fn observe(&mut self, tx: &Events, v: &Value) -> Option<Reply> {
        let parent = parent_key(v);
        match v["type"].as_str().unwrap_or_default() {
            "stream_event" => self.stream(tx, parent, &v["event"]),
            "assistant" => self.assistant(tx, parent, v),
            "user" => self.user(tx, parent, v),
            "system" => self.system(tx, v),
            "tool_progress" => self.progress(tx, parent, v),
            "tool_use_summary" => turn::activity(tx, "tool_summary", v),
            "auth_status" => turn::activity(tx, "authentication", v),
            "prompt_suggestion" => turn::activity(tx, "suggestion", v),
            "rate_limit_event" => rate_limit(tx, v),
            "control_response" => turn::activity(tx, "control", &v["response"]["subtype"]),
            "control_cancel_request" => turn::activity(tx, "request_cancelled", v),
            "command_lifecycle" => turn::activity(tx, "input", v),
            "conversation_reset" => {
                self.transcript.reset(tx);
                *self = Self {
                    reset: true,
                    ..Self::default()
                };
                turn::activity(tx, "reset", v);
            }
            "result" if parent.is_empty() => return Some(self.result(tx, v)),
            "result" => turn::activity(
                tx,
                "subagent",
                &json!({"parent_id":parent,"status":v["subtype"]}),
            ),
            "keep_alive" | "ping" => {}
            name => turn::unknown(tx, name),
        }
        None
    }

    fn stream(&mut self, tx: &Events, parent: &str, e: &Value) {
        if e["type"] == "message_start" {
            self.context(tx, parent, &e["message"]);
            self.serial += 1;
            let id = e["message"]["id"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("stream-{}", self.serial));
            self.messages.insert(parent.into(), id);
            if parent.is_empty() {
                self.stop = None;
            }
            return;
        }
        let message = self
            .messages
            .entry(parent.into())
            .or_insert_with(|| "legacy".into());
        let index = e["index"].as_u64().unwrap_or(0);
        let key = format!("{parent}:{message}:{index}");
        match e["type"].as_str().unwrap_or_default() {
            "content_block_start" => {
                let b = &e["content_block"];
                self.indices
                    .entry(format!("{parent}:{message}"))
                    .or_default()
                    .push(index);
                self.blocks.insert(key.clone(), b.clone());
                self.block(tx, parent, &key, b);
            }
            "content_block_delta" => {
                if !self.blocks.contains_key(&key) {
                    let kind = e["delta"]["type"]
                        .as_str()
                        .unwrap_or_default()
                        .trim_end_matches("_delta");
                    self.indices
                        .entry(format!("{parent}:{message}"))
                        .or_default()
                        .push(index);
                    self.blocks.insert(key.clone(), json!({"type":kind}));
                }
                self.delta(tx, parent, &key, &e["delta"]);
            }
            "content_block_stop" => self.finish_input(tx, parent, &key),
            "message_delta" if parent.is_empty() => {
                if let Some(s) = e["delta"]["stop_reason"].as_str() {
                    self.stop = Some(s.into());
                }
                if !e["delta"]["container"].is_null() {
                    turn::activity(tx, "container", &e["delta"]["container"]);
                }
            }
            "message_stop" | "message_delta" | "ping" => {}
            name => turn::unknown(tx, name),
        }
    }

    fn delta(&mut self, tx: &Events, parent: &str, key: &str, d: &Value) {
        match d["type"].as_str().unwrap_or_default() {
            "text_delta" => {
                let text = d["text"].as_str().unwrap_or_default();
                if parent.is_empty() {
                    self.transcript.delta(tx, key, text);
                } else {
                    turn::activity(
                        tx,
                        "subagent",
                        &json!({"parent_id":parent,"id":key,"delta":text}),
                    );
                }
            }
            "thinking_delta" if parent.is_empty() => {
                self.thoughts.insert(key.to_owned());
                thinking(tx, key, d);
            }
            "thinking_delta" | "signature_delta" => {}
            "input_json_delta" => {
                if let Some(part) = d["partial_json"].as_str() {
                    self.json.entry(key.into()).or_default().push_str(part);
                }
            }
            "citations_delta" => {
                turn::activity(tx, "citation", &json!({"id":key,"citation":d["citation"]}))
            }
            "compaction_delta" => turn::activity(tx, "compaction", d),
            name => turn::unknown(tx, name),
        }
    }

    fn finish_input(&mut self, tx: &Events, parent: &str, key: &str) {
        if let Some(text) = self.json.remove(key)
            && let Some(id) = self.blocks.get(key).and_then(|b| b["id"].as_str())
            && let Ok(input) = serde_json::from_str::<Value>(&text)
        {
            self.transcript.tool(
                tx,
                &scoped(parent, id),
                json!({"arguments":input,"parent_id":parent_id(parent)}),
            );
        }
    }

    fn context(&mut self, tx: &Events, parent: &str, msg: &Value) {
        if !parent.is_empty() {
            return;
        }
        let used = counters(&msg["usage"])["input_tokens"]
            .as_u64()
            .unwrap_or_default();
        if used > 0 && self.used != Some(used) {
            self.used = Some(used);
            turn::context(tx, used, None);
        }
    }

    fn assistant(&mut self, tx: &Events, parent: &str, v: &Value) {
        if let Some(uuid) = v["uuid"].as_str()
            && !self.seen.insert(uuid.into())
        {
            return;
        }
        self.revise(tx, parent, v);
        let msg = &v["message"];
        self.context(tx, parent, msg);
        self.serial += 1;
        let fallback = format!("full-{}", self.serial);
        let id = msg["id"]
            .as_str()
            .or_else(|| self.messages.get(parent).map(String::as_str))
            .or_else(|| v["uuid"].as_str())
            .unwrap_or(&fallback);
        let prefix = format!("{parent}:{id}");
        let Some(content) = msg["content"].as_array() else {
            return;
        };
        for (i, b) in content.iter().enumerate() {
            let index = self.index(&prefix, i, content.len(), b);
            let key = match (index, v["uuid"].as_str()) {
                (None, Some(uuid)) => format!("{prefix}:full:{uuid}"),
                _ => format!("{prefix}:{}", index.unwrap_or(i as u64)),
            };
            if let Some(uuid) = v["uuid"].as_str() {
                self.keys.entry(uuid.into()).or_default().push(key.clone());
            }
            self.block(tx, parent, &key, b);
        }
    }

    fn retract(&mut self, tx: &Events, uuids: &Value) {
        for uuid in uuids
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            for key in self.keys.remove(uuid).into_iter().flatten() {
                self.transcript.discard(tx, &key);
            }
        }
    }

    fn revise(&mut self, tx: &Events, parent: &str, v: &Value) {
        self.retract(tx, &v["supersedes"]);
        if parent.is_empty() {
            if let Some(err) = v["error"].as_str() {
                turn::notice(tx, "error", err);
                self.error = Some(err.into());
            } else if v["aborted"] == true {
                self.error = Some("Assistant stream was interrupted.".into());
            } else {
                self.error = None;
            }
            if let Some(reason) = v["message"]["stop_reason"].as_str() {
                self.stop = Some(reason.into());
            }
        }
        if !v["supersedes"].is_null() || v["aborted"] == true {
            turn::activity(
                tx,
                "revision",
                &json!({"uuid":v["uuid"],"supersedes":v["supersedes"],"aborted":v["aborted"]}),
            );
        }
    }

    fn index(&mut self, prefix: &str, i: usize, len: usize, b: &Value) -> Option<u64> {
        if len > 1 {
            self.indices.remove(prefix);
            return Some(i as u64);
        }
        let indices = self.indices.get_mut(prefix)?;
        let pos = indices.iter().position(|n| {
            self.blocks
                .get(&format!("{prefix}:{n}"))
                .is_some_and(|raw| raw["type"] == b["type"] && raw["id"] == b["id"])
        })?;
        Some(indices.remove(pos))
    }

    fn block(&mut self, tx: &Events, parent: &str, key: &str, b: &Value) {
        match b["type"].as_str().unwrap_or_default() {
            "text" => {
                let text = b["text"].as_str().unwrap_or_default();
                if parent.is_empty() {
                    self.transcript.snapshot(tx, key, text);
                } else if !text.is_empty() {
                    turn::activity(
                        tx,
                        "subagent",
                        &json!({"parent_id":parent,"id":key,"text":text}),
                    );
                }
                if !b["citations"].is_null() {
                    turn::activity(
                        tx,
                        "citation",
                        &json!({"id":key,"citations":b["citations"]}),
                    );
                }
            }
            "tool_use" | "server_tool_use" | "mcp_tool_use" => {
                let id = b["id"].as_str().unwrap_or_default();
                self.transcript.tool(tx,&scoped(parent,id),json!({"tool":b["name"],"arguments":b["input"],
                    "server":b["server_name"],"parent_id":parent_id(parent),"status":"in_progress"}));
            }
            "thinking" if parent.is_empty() && !self.thoughts.contains(key) => thinking(tx, key, b),
            "thinking" | "redacted_thinking" => {}
            "compaction" => turn::activity(tx, "compaction", b),
            "fallback" => turn::activity(tx, "model", b),
            "container_upload" | "image" | "document" | "search_result" => {
                turn::activity(tx, "content", b)
            }
            "mcp_tool_listing" | "tool_addition" | "tool_removal" => {
                turn::activity(tx, "integration", b)
            }
            "tool_result"
            | "web_search_tool_result"
            | "web_fetch_tool_result"
            | "advisor_tool_result"
            | "code_execution_tool_result"
            | "bash_code_execution_tool_result"
            | "text_editor_code_execution_tool_result"
            | "tool_search_tool_result"
            | "mcp_tool_result" => self.tool_result(tx, parent, b),
            name => turn::unknown(tx, name),
        }
    }

    fn user(&mut self, tx: &Events, parent: &str, v: &Value) {
        for block in v["message"]["content"].as_array().into_iter().flatten() {
            if block.get("tool_use_id").is_some() {
                self.tool_result(tx, parent, block);
            }
        }
        if v["isReplay"] == true {
            turn::activity(tx, "input", &json!({"id":v["uuid"],"replay":true}));
        }
    }

    fn tool_result(&mut self, tx: &Events, parent: &str, b: &Value) {
        let Some(id) = b["tool_use_id"].as_str() else {
            return;
        };
        let failed = b["is_error"] == true
            || b["content"]["type"]
                .as_str()
                .is_some_and(|t| t.ends_with("_error"));
        self.transcript.tool(
            tx,
            &scoped(parent, id),
            json!({"output":b["content"],"parent_id":parent_id(parent),
            "status":if failed {"failed"} else {"completed"}}),
        );
    }

    fn progress(&mut self, tx: &Events, parent: &str, v: &Value) {
        let id = v["tool_use_id"].as_str().unwrap_or_default();
        self.transcript.tool(tx,&scoped(parent,id),json!({"tool":v["tool_name"],"parent_id":parent_id(parent),
            "progress":v["description"],"elapsed":v["elapsed_time_seconds"],"status":"in_progress"}));
    }

    fn compact(&mut self, tx: &Events, v: &Value) {
        if parent_key(v).is_empty()
            && let Some(phase) = self.boundaries.system_message(v)
        {
            self.transcript.flush(tx);
            if phase == crate::compaction::Phase::Completed {
                self.used = None;
            }
            phase.emit(tx);
        }
    }

    fn system(&mut self, tx: &Events, v: &Value) {
        let subtype = v["subtype"].as_str().unwrap_or_default();
        let kind = match subtype {
            "init" => return initialized(tx, v),
            "compact_boundary" => return self.compact(tx, v),
            "status" if v["status"] == "compacting" || !v["compact_result"].is_null() => {
                return self.compact(tx, v);
            }
            "status" | "session_state_changed" => {
                if let Some(status) = v["status"].as_str() {
                    turn::status(tx, status);
                }
                "session_info"
            }
            "api_retry" => "retry",
            "control_request_progress" => "control",
            "model_refusal_fallback" => {
                self.retract(tx, &v["retracted_message_uuids"]);
                self.error = None;
                self.stop = None;
                "model"
            }
            "model_refusal_no_fallback" => {
                self.stop = Some("refusal".into());
                "notice"
            }
            "local_command_output" => "command_output",
            "hook_started" | "hook_progress" | "hook_response" => "hook",
            "plugin_install" => "integration",
            "task_notification"
            | "task_started"
            | "task_updated"
            | "task_progress"
            | "background_tasks_changed" => "task",
            "thinking_tokens" => "token_progress",
            "commands_changed" => "commands",
            "files_persisted" => "files",
            "memory_recall" => "memory",
            "elicitation_complete" => "elicitation_complete",
            "permission_denied" => {
                if let Some(id) = v["tool_use_id"].as_str() {
                    let parent = parent_key(v);
                    self.transcript.tool(tx,&scoped(parent,id),json!({"tool":v["tool_name"],"parent_id":parent_id(parent),
                        "status":"declined","output":v.get("message").unwrap_or(&v["decision_reason"])}));
                }
                "permission_denied"
            }
            "worker_shutting_down"
            | "mirror_error"
            | "session_writes_lost"
            | "notification"
            | "informational" => "notice",
            _ => return turn::unknown(tx, subtype),
        };
        turn::activity(tx, kind, v);
    }

    fn result(&mut self, tx: &Events, v: &Value) -> Reply {
        emit_usage(tx, v, self.used, self.reset);
        for denial in v["permission_denials"].as_array().into_iter().flatten() {
            turn::activity(tx, "permission_denied", denial);
        }
        if v["queued_turn_count"].as_u64().unwrap_or(0) > 0 {
            turn::activity(tx, "queue", &json!({"count":v["queued_turn_count"]}));
        }
        if !v["structured_output"].is_null() {
            turn::activity(tx, "structured_output", &v["structured_output"]);
        }
        self.transcript.settle(tx, "cancelled");
        let subtype = v["subtype"].as_str().unwrap_or_default();
        let terminal = v["terminal_reason"].as_str().unwrap_or_default();
        let failed = v["is_error"] == true || subtype.starts_with("error_") || self.error.is_some();
        let mut answer = self
            .transcript
            .result(if failed { None } else { v["result"].as_str() });
        if answer.is_empty() && !v["structured_output"].is_null() {
            answer = v["structured_output"].to_string();
        }
        if let Some(reason) = termination(subtype, terminal, failed) {
            let msg = v["errors"][0]
                .as_str()
                .or_else(|| v["startup_failure_reason"].as_str())
                .or(self.error.as_deref())
                .or_else(|| v["result"].as_str().filter(|_| failed))
                .unwrap_or_default();
            let (reason, retry) = failure(reason, self.error.as_deref());
            return Reply::stopped(answer, reason, msg).with_retry(retry);
        }
        let reason = v["stop_reason"]
            .as_str()
            .or(self.stop.as_deref())
            .unwrap_or("end_turn");
        match reason {
            "tool_use" if terminal == "completed" => Reply::success(answer),
            "model_context_window_exceeded" => Reply::from_reason(answer, "max_tokens"),
            _ => Reply::from_reason(answer, reason),
        }
    }

    pub fn interrupted(&mut self, tx: &Events, reason: &str, message: &str) -> Reply {
        self.transcript.settle(tx, "cancelled");
        Reply::stopped(
            self.transcript.text(),
            reason,
            self.error.as_deref().unwrap_or(message),
        )
    }
}

fn initialized(tx: &Events, v: &Value) {
    turn::activity(tx, "commands", &v["slash_commands"]);
    turn::activity(
        tx,
        "session_info",
        &json!({
            "session_id":v["session_id"],"subtype":"init","model":v["model"],
            "mode":v["permissionMode"],"effort":v["effort"],"version":v["claude_code_version"]
        }),
    );
}

fn parent_key(v: &Value) -> &str {
    v["parent_tool_use_id"]
        .as_str()
        .or_else(|| v["agent_id"].as_str())
        .unwrap_or_default()
}

fn scoped(parent: &str, id: &str) -> String {
    if parent.is_empty() || id.is_empty() {
        id.to_owned()
    } else {
        format!("{parent}:{id}")
    }
}

fn parent_id(parent: &str) -> Option<&str> {
    (!parent.is_empty()).then_some(parent)
}

fn failure(reason: &'static str, error: Option<&str>) -> (&'static str, bool) {
    match (reason, error) {
        ("failed", Some("rate_limit")) | ("rate_limit", _) => ("rate_limit", true),
        ("failed", Some("max_output_tokens")) => ("max_tokens", false),
        ("failed", Some("overloaded" | "server_error")) => ("failed", true),
        _ => (reason, false),
    }
}

fn termination(subtype: &str, terminal: &str, failed: bool) -> Option<&'static str> {
    match (subtype, terminal) {
        ("error_max_turns", _) | (_, "max_turns") => Some("max_turn_requests"),
        ("error_max_budget_usd", _) | (_, "budget_exhausted") => Some("max_budget"),
        ("error_max_structured_output_retries", _) | (_, "structured_output_retry_exhausted") => {
            Some("structured_output_limit")
        }
        (_, "aborted_streaming" | "aborted_tools") => Some("cancelled"),
        (_, "blocking_limit" | "five_hour_line_reached" | "rapid_refill_breaker") => {
            Some("rate_limit")
        }
        (_, "prompt_too_long") => Some("context_limit"),
        (
            _,
            "image_error"
            | "model_error"
            | "api_error"
            | "malformed_tool_use_exhausted"
            | "turn_setup_failed"
            | "tool_deferred_unavailable",
        ) => Some("failed"),
        (_, "stop_hook_prevented" | "hook_stopped") => Some("hook_stopped"),
        (_, "tool_deferred" | "background_requested") => Some("deferred"),
        (_, "" | "completed" | "conversation_ended") if !failed => None,
        _ => Some("failed"),
    }
}

fn thinking(tx: &Events, key: &str, b: &Value) {
    if let Some(text) = b["thinking"].as_str().filter(|s| !s.is_empty()) {
        let _ = tx.send(json!({"type":"thinking","kind":"summary","item_id":key,"detail":text}));
    } else {
        turn::status(tx, "Thinking...");
    }
}

fn rate_limit(tx: &Events, v: &Value) {
    let windows = crate::usage_parse::parse_cli_rate_limit_event(v);
    if !windows.is_empty() {
        let _ = tx.send(json!({"type":"rate_limits","windows":windows}));
    }
    turn::activity(tx, "rate_limits", &v["rate_limit_info"]);
}

fn counters(u: &Value) -> Value {
    let read = |a: &str, b: &str| u[a].as_u64().or_else(|| u[b].as_u64()).unwrap_or_default();
    let input = read("input_tokens", "inputTokens");
    let cached = read("cache_read_input_tokens", "cacheReadInputTokens");
    let writes = read("cache_creation_input_tokens", "cacheCreationInputTokens");
    json!({"input_tokens":input.saturating_add(cached).saturating_add(writes),
        "cached_input_tokens":cached,"cache_write_tokens":writes,"output_tokens":read("output_tokens","outputTokens"),
        "reported_cost_usd":u["costUSD"],"context_window":u["contextWindow"]})
}

fn emit_usage(tx: &Events, v: &Value, used: Option<u64>, reset: bool) {
    let mut frame = counters(&v["usage"]);
    let mut models = json!({});
    if let Some(usage) = v["modelUsage"].as_object() {
        for (model, u) in usage {
            models[model] = counters(u);
        }
        if usage.len() == 1
            && let Some((model, u)) = usage.iter().next()
        {
            frame["model"] = json!(model);
            frame["context_window"] = u["contextWindow"].clone();
        }
    }
    if v["usage"].is_null() && v["total_cost_usd"].is_null() && v["modelUsage"].is_null() {
        return;
    }
    frame["type"] = json!("usage");
    frame["external_session_id"] = v["session_id"].clone();
    frame["context_used"] = used.map_or_else(|| frame["input_tokens"].clone(), Value::from);
    frame["reported_cost_usd"] = v["total_cost_usd"].clone();
    frame["cost_scope"] = json!("session");
    frame["model_totals"] = models;
    frame["reset"] = json!(reset);
    let _ = tx.send(frame);
}
