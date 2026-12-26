use std::collections::{HashMap, VecDeque};

use serde_json::{Value, json};

use crate::transcript::Transcript;
use crate::turn::{self, Events, Reply};
use crate::vibe_patch;

#[derive(Default)]
pub struct Session {
    pub session: Value,
    pub watermark: u64,
    totals: Value,
    pub interactive: bool,
    pub recovering: Option<String>,
    pub early: VecDeque<Value>,
    pub callbacks: Vec<Value>,
}

impl Session {
    pub fn take(&mut self) -> Self {
        let previous = std::mem::take(self);
        self.interactive = previous.interactive;
        previous
    }

    pub fn adopt(&mut self, state: &Value) {
        self.watermark = state["eventId"].as_u64().unwrap_or_default();
        self.session = state["session"].clone();
        self.totals = tokens(&self.session["tokenUsage"]);
        self.callbacks = state["activeCallbacks"]
            .as_array()
            .cloned()
            .unwrap_or_default();
    }
}

pub enum Step {
    Next,
    Recover,
    Complete(Value),
}

#[derive(Default)]
pub struct Projection {
    transcript: Transcript,
    entries: HashMap<String, Value>,
    summaries: HashMap<String, String>,
    usage: Value,
    baseline: Value,
    pub session: Session,
    pub turn: String,
    pub closed_callbacks: Vec<String>,
    pub callback_snapshot: Option<Vec<String>>,
}

impl Projection {
    pub fn new(session: Session, turn: &str) -> Self {
        Self {
            baseline: session.totals.clone(),
            session,
            turn: turn.to_owned(),
            ..Self::default()
        }
    }

    pub fn id(&self) -> &str {
        self.session.session["id"].as_str().unwrap_or_default()
    }

    pub fn observe(
        &mut self,
        tx: &Events,
        frame: &Value,
        steering: &mut crate::steering::Steering,
    ) -> Step {
        let p = &frame["params"];
        let method = frame["method"].as_str().unwrap_or_default();
        let event_id = p["eventId"].as_u64().unwrap_or_default();
        if matches!(method, "session/compacted" | "session/contextCleared") {
            if p["oldSessionId"] != self.id() {
                return Step::Next;
            }
            if p["state"]["session"]["id"] != p["sessionId"] || p["state"]["eventId"] != event_id {
                return Step::Recover;
            }
            self.transcript.flush(tx);
            self.transcript.reset(tx);
            if method == "session/compacted" {
                crate::compaction::Phase::Completed.emit(tx);
            } else {
                turn::activity(tx, "reset", &json!({"sessionId":p["sessionId"]}));
            }
            self.baseline = Value::Null;
            self.usage = Value::Null;
            self.entries.clear();
            self.summaries.clear();
            return self.snapshot(tx, &p["state"]);
        }
        if p["sessionId"].as_str().is_some_and(|s| s != self.id()) {
            return Step::Next;
        }
        if p["turn"]["sessionId"]
            .as_str()
            .is_some_and(|s| s != self.id())
        {
            return Step::Next;
        }
        if event_id > 0 {
            if event_id <= self.session.watermark {
                return Step::Next;
            }
            if self.session.watermark.checked_add(1) != Some(event_id)
                && method != "session/snapshot"
            {
                return Step::Recover;
            }
        }
        let step = self.reduce(tx, method, p, steering);
        if event_id > 0 && !matches!(step, Step::Recover) {
            self.session.watermark = event_id;
        }
        step
    }

    fn reduce(
        &mut self,
        tx: &Events,
        method: &str,
        p: &Value,
        steering: &mut crate::steering::Steering,
    ) -> Step {
        match method {
            "session/snapshot" => {
                if p["state"]["session"]["id"] != self.id() || p["state"]["eventId"] != p["eventId"]
                {
                    return Step::Recover;
                }
                return self.snapshot(tx, &p["state"]);
            }
            "session/updated" => {
                let Some(next) = vibe_patch::apply(&self.session.session, &p["patch"]) else {
                    return Step::Recover;
                };
                if next["id"] != self.id() {
                    return Step::Recover;
                }
                self.session_changed(tx, next);
            }
            "history/entryAdded" => self.entry(tx, &p["entry"]),
            "history/entryUpdated" => return self.patch(tx, p),
            "turn/steered" if p["turnId"] == self.turn => {
                if let Some(id) = p["deliveryId"]
                    .as_str()
                    .or_else(|| p["messageEntryId"].as_str())
                {
                    steering.receipt(id, true);
                }
            }
            "turn/completed" if p["turn"]["id"] == self.turn => {
                return Step::Complete(p["turn"].clone());
            }
            "turn/started" if p["turn"]["id"] == self.turn => turn::status(tx, "Thinking..."),
            "turn/steered" | "turn/completed" | "turn/started" => {}
            "turn/queueUpdated" => turn::activity(tx, "queue", &p["queue"]),
            "session/statsUpdated" => self.stats(tx, p),
            "session/childSessionUpdated" => turn::activity(tx, "subagent", &p["childSession"]),
            "artifacts/created" | "artifacts/updated" | "artifacts/dismissed" => turn::activity(
                tx,
                "artifact",
                &json!({"method":method,"params":p["artifact"]}),
            ),
            "subscriptions/updated" => turn::activity(tx, "subscriptions", p),
            "connection/resync" => return Step::Recover,
            _ => notice(tx, method, p),
        }
        Step::Next
    }

    fn session_changed(&mut self, tx: &Events, next: Value) {
        let old = &self.session.session;
        if next["tokenUsage"] != old["tokenUsage"] {
            self.session.totals = tokens(&next["tokenUsage"]);
        }
        if next["title"] != old["title"] {
            turn::activity(tx, "session_info", &json!({"title":next["title"]}));
        }
        if next["goal"] != old["goal"] {
            turn::activity(tx, "goal", &next["goal"]);
        }
        if next["model"] != old["model"]
            || next["agent"] != old["agent"]
            || next["approvalPolicy"] != old["approvalPolicy"]
        {
            turn::activity(
                tx,
                "configuration",
                &json!({"model":next["model"],"agent":next["agent"]["name"],
                "mode":next["approvalPolicy"]["name"]}),
            );
        }
        self.session.session = next;
    }

    pub fn snapshot(&mut self, tx: &Events, state: &Value) -> Step {
        self.session.adopt(state);
        if state["session"]["tokenUsage"].is_object() {
            self.usage = Value::Null;
        }
        if let Some(history) = state["history"].as_array()
            && state["historyBeforeCursor"].is_null()
        {
            let ids: std::collections::HashSet<_> =
                history.iter().filter_map(|e| e["id"].as_str()).collect();
            self.entries.retain(|id, entry| {
                let keep = ids.contains(id.as_str());
                if !keep && entry["type"] == "message" {
                    self.transcript.discard(tx, id);
                }
                keep
            });
        }
        self.callback_snapshot = Some(
            self.session
                .callbacks
                .iter()
                .filter_map(|cb| cb["callbackId"].as_str().map(str::to_owned))
                .collect(),
        );
        for entry in state["history"].as_array().into_iter().flatten() {
            self.entry(tx, entry);
        }
        if let Some(retry) = state.get("retrying").filter(|v| !v.is_null()) {
            turn::activity(tx, "retry", retry);
        }
        for child in state["childSessions"].as_array().into_iter().flatten() {
            turn::activity(tx, "subagent", child);
        }
        for t in state["turns"].as_array().into_iter().flatten() {
            if t["id"] == self.turn
                && matches!(
                    t["status"].as_str(),
                    Some("completed" | "interrupted" | "failed")
                )
            {
                return Step::Complete(t.clone());
            }
        }
        Step::Next
    }

    fn patch(&mut self, tx: &Events, p: &Value) -> Step {
        if p["turnId"].as_str().is_some_and(|t| t != self.turn) {
            return Step::Next;
        }
        let Some(id) = p["entryId"].as_str() else {
            return Step::Recover;
        };
        let Some(prev) = self.entries.get(id) else {
            return Step::Recover;
        };
        let Some(next) = vibe_patch::apply(prev, &p["patch"]) else {
            return Step::Recover;
        };
        if next["id"] != id || next["turnId"] != prev["turnId"] {
            return Step::Recover;
        }
        self.entry(tx, &next);
        Step::Next
    }

    fn entry(&mut self, tx: &Events, entry: &Value) {
        if entry["turnId"] != self.turn
            || entry["sessionId"]
                .as_str()
                .is_some_and(|id| id != self.id())
        {
            return;
        }
        let Some(id) = entry["id"].as_str() else {
            return;
        };
        if self.entries.get(id) == Some(entry) {
            return;
        }
        self.entries.insert(id.into(), entry.clone());
        match entry["type"].as_str().unwrap_or_default() {
            "message" if entry["outcome"]["type"] == "discarded" => {
                self.transcript.discard(tx, id);
                turn::activity(
                    tx,
                    "revision",
                    &json!({"id":id,"cause":entry["outcome"]["cause"]}),
                );
            }
            "message" if entry["role"] == "assistant" => {
                let mut text = String::new();
                for b in entry["content"].as_array().into_iter().flatten() {
                    if b["type"] == "text" {
                        text.push_str(b["text"].as_str().unwrap_or_default());
                    } else {
                        turn::activity(tx, "content", b);
                    }
                }
                self.transcript.snapshot(tx, id, &text);
            }
            "message" => turn::activity(tx, "input", &json!({"id":id,"role":entry["role"]})),
            "reasoning" => self.summary(tx, id, entry),
            "effect" => self.effect(tx, id, entry),
            "callback" => {
                if matches!(
                    entry["state"]["status"].as_str(),
                    Some("answered" | "cancelled" | "expired")
                ) && let Some(callback) = entry["callbackId"].as_str()
                {
                    self.closed_callbacks.push(callback.into());
                }
                turn::activity(
                    tx,
                    "callback",
                    &json!({"id":id,"state":entry["state"]["status"],"title":entry["title"]}),
                );
            }
            "notice" => turn::activity(tx, "notice", entry),
            "checkpoint" => turn::activity(tx, "checkpoint", entry),
            "agent_result" => turn::activity(tx, "subagent", entry),
            name => turn::unknown(tx, name),
        }
    }

    fn summary(&mut self, tx: &Events, id: &str, entry: &Value) {
        let text = entry["summary"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("\n");
        let old = self.summaries.entry(id.into()).or_default();
        if let Some(delta) = text.strip_prefix(old.as_str()) {
            if delta.is_empty() {
                turn::status(tx, "Thinking...");
            } else {
                let _ = tx
                    .send(json!({"type":"thinking","kind":"summary","item_id":id,"detail":delta}));
            }
        } else {
            turn::activity(tx, "reasoning_summary", &json!({"id":id,"text":text}));
        }
        *old = text;
    }

    fn effect(&mut self, tx: &Events, id: &str, entry: &Value) {
        let detail = &entry["detail"];
        let state = &entry["state"];
        let kind = detail["kind"].as_str().unwrap_or_default();
        if kind.contains("todo") {
            turn::activity(tx, "plan", detail);
        }
        let mut patch = json!({
            "tool":entry["title"],"kind":kind,"arguments":detail,"status":state["status"],
            "entry_id":id,"state":state,"duration_ms":state["durationMs"]
        });
        let output = ["error", "output", "reason"]
            .into_iter()
            .find_map(|k| state.get(k).filter(|v| !v.is_null()));
        if let Some(value) = output {
            patch["output"] = value.clone();
        } else {
            patch["output_snapshot"] = state["outputText"].clone();
        }
        if let Some(fields) = patch["state"].as_object_mut() {
            fields.retain(|field, value| match field.as_str() {
                "outputText" => output.is_some_and(|v| v != value),
                "output" | "error" | "reason" => output != Some(value),
                _ => true,
            });
        }
        self.transcript
            .tool(tx, entry["toolCallId"].as_str().unwrap_or(id), patch);
    }

    fn stats(&mut self, tx: &Events, p: &Value) {
        let s = &p["stats"];
        let used = s["contextTokens"]
            .as_u64()
            .or_else(|| self.session.session["contextUsage"]["totalTokens"].as_u64());
        let previous = (
            self.usage["context_used"].as_u64(),
            self.usage["context_window"].as_u64(),
        );
        let window = p["contextWindow"].as_u64().or(previous.1);
        if let Some(tokens) = used
            && previous != (used, window)
        {
            turn::context(tx, tokens, window);
        }
        let last = json!({"input_tokens":s["lastTurnPromptTokens"],"output_tokens":s["lastTurnCompletionTokens"],
            "cached_input_tokens":s["lastTurnCachedTokens"]});
        let total = json!({"inputTokens":s["sessionPromptTokens"],"outputTokens":s["sessionCompletionTokens"],
            "cachedInputTokens":s["sessionCachedTokens"]});
        self.usage = if s["sessionPromptTokens"].is_number() {
            self.session.totals = tokens(&total);
            let mut counts = self.session.totals.clone();
            counts["token_scope"] = json!("session");
            counts["last"] = last;
            counts
        } else {
            last
        };
        self.usage["context_used"] = json!(used);
        self.usage["context_window"] = json!(window);
    }

    pub fn finish(mut self, tx: &Events, t: &Value) -> (Session, Reply) {
        if self.usage.is_null() {
            self.usage = self.session.totals.clone();
            if self.usage.is_object() {
                self.usage["token_scope"] = json!("session");
            }
        }
        if self.usage.is_object() {
            if self.usage["token_scope"] == "session" && self.session.totals.is_object() {
                for key in ["input_tokens", "output_tokens", "cached_input_tokens"] {
                    self.usage[key] = self.session.totals[key].clone();
                }
            }
            if !self.usage["context_used"].is_number() {
                self.usage["context_used"] =
                    self.session.session["contextUsage"]["totalTokens"].clone();
            }
            self.usage["token_baseline"] = self.baseline.clone();
            self.usage["external_session_id"] = json!(self.id());
            self.usage["type"] = json!("usage");
            let _ = tx.send(self.usage);
        }
        self.transcript.settle(tx, "cancelled");
        let text = self.transcript.result(t["finalAnswer"].as_str());
        let mut reply = outcome(text, t);
        if let Some(stop) = reply.stop.as_mut() {
            stop.retryable = t["retryable"] == true;
        }
        (self.session, reply)
    }
}

fn runtime_info(tx: &Events, p: &Value) {
    let runtime = p.get("runtime").unwrap_or(p);
    turn::activity(
        tx,
        "configuration",
        &json!({
            "model":runtime["config"]["activeModel"]["alias"],
            "mode":runtime["activeApprovalPolicy"]["name"],
            "agent":runtime["activeAgent"]["name"],
            "context_window":runtime["contextWindow"]
        }),
    );
}

fn notice(tx: &Events, method: &str, p: &Value) {
    match method {
        "warning" | "error" => {
            let detail = p.get(method).unwrap_or(p);
            turn::activity(
                tx,
                "notice",
                &json!({"severity":method,"message":detail["message"],"code":detail["code"]}),
            );
        }
        "turn/retrying" => turn::activity(tx, "retry", p),
        "server/closing" => turn::notice(tx, "warning", "The agent server is shutting down."),
        "session/released"
        | "session/lease/ended"
        | "session/lease/updated"
        | "session/states/changed"
        | "session/stored/updated" => turn::activity(tx, "session_info", p),
        "runtime/updated" | "config/changed" => {
            runtime_info(tx, p);
        }
        "mcp_catalog/authRequired"
        | "connector_catalog/authRequired"
        | "connector_catalog/authFailed"
        | "mcp/authUrl"
        | "mcp_catalog/authUrl"
        | "connector_catalog/authUrl" => {
            turn::activity(
                tx,
                "authentication",
                &json!({"method":method,"params":{
                "title":p.get("alias").unwrap_or(&p["name"]),"reason":p.get("reason").unwrap_or(&p["code"]),
                "status":if method.ends_with("Failed") {"Sign-in failed"}else{"Sign-in required"}}}),
            );
        }
        "session/sideQuestion/delta" => turn::activity(
            tx,
            "session_message",
            &json!({"messageId":p["requestId"],"delta":p["text"]}),
        ),
        "subscriptions/attention" => turn::activity(tx, "subscriptions", p),
        "tools/cancel" | "agentSocket/aborted" => {
            turn::activity(tx, "request_cancelled", &json!({"id":p["requestId"]}))
        }
        "imports/updated"
        | "storage/usage/updated"
        | "storage/leftovers/clean/progress"
        | "voice/transcriptionDelta"
        | "voice/narrationPrep"
        | "voice/narrationDone"
        | "voice/narrationError" => {}
        _ => turn::unknown(tx, method),
    }
}

fn tokens(v: &Value) -> Value {
    if v.is_null() {
        return Value::Null;
    }
    json!({"input_tokens":v["inputTokens"],"output_tokens":v["outputTokens"],"cached_input_tokens":v["cachedInputTokens"]})
}

fn outcome(text: String, t: &Value) -> Reply {
    if let Some(message) = t["rejectReason"].as_str() {
        return Reply::stopped(text, "refusal", message);
    }
    if let Some(message) = t["skipReason"].as_str() {
        return Reply::stopped(text, "skipped", message);
    }
    match (t["status"].as_str(), t["budgetStopReason"].as_str()) {
        (Some("interrupted"), Some("price_limit")) => Reply::stopped(text, "max_budget", ""),
        (Some("interrupted"), Some("token_limit")) => Reply::stopped(text, "max_tokens", ""),
        (Some("interrupted"), _) => Reply::from_reason(text, "interrupted"),
        (Some("completed"), _) if t["error"].is_null() => {
            Reply::from_reason(text, t["stopReason"].as_str().unwrap_or("completed"))
        }
        _ => Reply::stopped(
            text,
            "failed",
            t["error"]["message"].as_str().unwrap_or("Turn failed."),
        ),
    }
}
