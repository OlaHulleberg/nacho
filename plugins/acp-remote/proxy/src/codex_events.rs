use std::collections::HashSet;

use serde_json::{Value, json};

use crate::transcript::Transcript;
use crate::turn::{self, Events, Reply};

#[derive(Default)]
pub struct CodexEvents {
    transcript: Transcript,
    boundaries: crate::compaction::Boundaries,
    summaries: HashSet<String>,
    completed: HashSet<String>,
    last_error: Option<String>,
    error_info: Value,
    tokens: Value,
    baseline: Value,
}

impl CodexEvents {
    pub fn flush_segment(&mut self, tx: &Events) {
        self.transcript.flush(tx);
        self.transcript.restart_part("legacy");
    }

    fn compacted(&mut self, tx: &Events, signal: crate::compaction::Signal, id: Option<&str>) {
        if let Some(phase) = self.boundaries.finish(signal, id) {
            self.flush_segment(tx);
            phase.emit(tx);
        }
    }

    pub fn before_turn(&mut self, tx: &Events, frame: &Value) {
        let p = &frame["params"];
        let method = frame["method"].as_str().unwrap_or_default();
        match method {
            "thread/tokenUsage/updated" => self.baseline = counters(&p["tokenUsage"]["total"]),
            "account/rateLimits/updated" => rate_limits(tx, p),
            "error" => turn::notice(
                tx,
                "warning",
                p["error"]["message"].as_str().unwrap_or_default(),
            ),
            name if !name.starts_with("item/") && !name.starts_with("turn/") => {
                activity(tx, method, p)
            }
            _ => {}
        }
    }

    pub fn observe(&mut self, tx: &Events, frame: &Value) -> bool {
        let p = &frame["params"];
        let id = p["itemId"].as_str().unwrap_or("legacy");
        let delta = p["delta"].as_str().unwrap_or_default();
        let method = frame["method"].as_str().unwrap_or_default();
        match method {
            "turn/started" => turn::status(tx, "Thinking..."),
            "turn/completed" => return true,
            "thread/compacted" => self.compacted(tx, crate::compaction::Signal::Status, None),
            "item/agentMessage/delta" => {
                if id == "legacy" {
                    self.transcript.restart_part(id);
                }
                self.transcript.delta(tx, id, delta);
            }
            "item/reasoning/summaryTextDelta" => {
                self.summaries.insert(id.into());
                summary(tx, id, delta);
            }
            "item/reasoning/summaryPartAdded" => {
                if self.summaries.contains(id) {
                    summary(tx, id, "\n\n");
                }
            }
            "item/reasoning/textDelta" => {}
            "item/started" | "item/completed" => {
                self.item(tx, &p["item"], method == "item/completed")
            }
            "item/commandExecution/outputDelta" | "item/fileChange/outputDelta" => {
                self.transcript.tool(tx, id, json!({"output_delta":delta}))
            }
            "item/commandExecution/terminalInteraction" => {
                self.transcript.tool(tx, id, json!({"interaction":p}))
            }
            "item/fileChange/patchUpdated" => {
                self.transcript
                    .tool(tx, id, json!({"changes":p["changes"]}))
            }
            "item/mcpToolCall/progress" => {
                self.transcript
                    .tool(tx, id, json!({"progress":p["message"]}))
            }
            "thread/tokenUsage/updated" => self.update_tokens(tx, p),
            "account/rateLimits/updated" => rate_limits(tx, p),
            "error" => self.error(tx, p),
            _ => activity(tx, method, p),
        }
        false
    }

    fn update_tokens(&mut self, tx: &Events, p: &Value) {
        if let Some((used, window)) = context_snapshot(p)
            && context_snapshot(&self.tokens) != Some((used, window))
        {
            turn::context(tx, used, window);
        }
        self.tokens = p.clone();
    }

    fn error(&mut self, tx: &Events, p: &Value) {
        let message = p["error"]["message"]
            .as_str()
            .or_else(|| p["message"].as_str())
            .unwrap_or("Agent reported an error");
        if p["willRetry"] == true {
            turn::activity(tx, "retry", &json!({"message":message}));
        } else {
            self.last_error = Some(message.to_owned());
            self.error_info = p["error"]["codexErrorInfo"].clone();
            turn::notice(tx, "error", message);
        }
    }

    fn item(&mut self, tx: &Events, item: &Value, done: bool) {
        let id = item["id"].as_str().unwrap_or("legacy");
        if done && id != "legacy" && !self.completed.insert(id.to_owned()) {
            if item["type"] == "agentMessage"
                && let Some(text) = item["text"].as_str()
            {
                self.transcript.snapshot(tx, id, text);
            }
            return;
        }
        match item["type"].as_str().unwrap_or_default() {
            "userMessage" => {
                turn::activity(tx, "input", &json!({"id":id,"clientId":item["clientId"]}))
            }
            "agentMessage" => self.message(tx, id, item, done),
            "reasoning" => {
                if done && !self.summaries.contains(id) {
                    let text = item["summary"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("\n\n");
                    summary(tx, id, &text);
                }
            }
            "commandExecution"
            | "fileChange"
            | "mcpToolCall"
            | "dynamicToolCall"
            | "webSearch"
            | "imageView"
            | "imageGeneration"
            | "collabAgentToolCall"
            | "sleep" => self.transcript.tool(tx, id, tool_patch(item, done)),
            "hookPrompt" => turn::activity(tx, "hook", item),
            "plan" => turn::activity(tx, "plan", item),
            "enteredReviewMode" | "exitedReviewMode" => turn::activity(tx, "review", item),
            "contextCompaction" if done => {
                self.compacted(tx, crate::compaction::Signal::Boundary, item["id"].as_str())
            }
            "contextCompaction" => {
                self.flush_segment(tx);
                self.boundaries.start().emit(tx);
            }
            "functionCallOutput" => turn::activity(
                tx,
                "function_output",
                &json!({
                    "id":id, "title":item["name"],"output":item["output"],"namespace":item["namespace"]
                }),
            ),
            "subAgentActivity" => turn::activity(tx, "subagent", item),
            name => turn::unknown(tx, name),
        }
    }

    fn message(&mut self, tx: &Events, id: &str, item: &Value, done: bool) {
        let asynchronous = item["delivery"] == "async" || item["questions"].is_array();
        if asynchronous && !done {
            self.flush_segment(tx);
        }
        if let Some(text) = item["text"].as_str()
            && (done || !text.is_empty())
        {
            self.transcript.snapshot(tx, id, text);
        }
        if asynchronous && done {
            self.flush_segment(tx);
        }
        if done
            && [
                "phase",
                "questions",
                "delivery",
                "moderation",
                "memoryCitation",
                "fileEnvironment",
            ]
            .iter()
            .any(|key| !item[*key].is_null())
        {
            let mut meta = item.clone();
            if let Some(obj) = meta.as_object_mut() {
                obj.remove("text");
            }
            turn::activity(tx, "annotation", &meta);
        }
    }

    pub fn finish(mut self, tx: &Events, thread: &str, result: &Value) -> Reply {
        for item in result["items"].as_array().into_iter().flatten() {
            self.item(tx, item, true);
        }
        self.transcript.settle(tx, "cancelled");
        emit_usage(tx, thread, &self.tokens, self.baseline);
        let text = self.transcript.text();
        let error = result["error"]["message"]
            .as_str()
            .or(self.last_error.as_deref());
        match result["status"].as_str() {
            Some("interrupted") => Reply::from_reason(text, "interrupted"),
            Some("completed") if result["error"].is_null() && error.is_none() => {
                Reply::success(text)
            }
            _ => {
                let info = result["error"]
                    .get("codexErrorInfo")
                    .filter(|v| !v.is_null())
                    .unwrap_or(&self.error_info);
                let (reason, retry) = failure(info);
                Reply::stopped(
                    text,
                    reason,
                    error.unwrap_or("Turn ended without a successful completion."),
                )
                .with_retry(retry)
            }
        }
    }
}

fn failure(info: &Value) -> (&'static str, bool) {
    let code = info
        .as_str()
        .or_else(|| info.as_object()?.keys().next().map(String::as_str));
    match code {
        Some("contextWindowExceeded") => ("context_limit", false),
        Some(
            "sessionBudgetExceeded"
            | "apiKeySpendLimitExceeded"
            | "projectSpendLimitExceeded"
            | "organizationSpendLimitExceeded"
            | "gatewaySpendLimitExceeded",
        ) => ("max_budget", false),
        Some("usageLimitExceeded" | "rateLimitExceeded") => ("rate_limit", true),
        Some("inferenceHookDenied") => ("hook_stopped", false),
        Some("cyberPolicy" | "bioPolicy" | "misalignmentPolicyViolation") => ("refusal", false),
        Some(
            "httpConnectionFailed"
            | "responseStreamConnectionFailed"
            | "responseStreamDisconnected"
            | "responseTooManyFailedAttempts"
            | "internalServerError"
            | "serverOverloaded"
            | "flexUnavailable"
            | "policyCapacityUnavailable",
        ) => ("failed", true),
        _ => ("failed", false),
    }
}

fn tool_patch(item: &Value, done: bool) -> Value {
    let kind = item["type"].as_str().unwrap_or_default();
    let name = item["tool"].as_str().unwrap_or(match kind {
        "commandExecution" => "run_command",
        "fileChange" => "file_change",
        "webSearch" => "web_search",
        _ => kind,
    });
    let first = |keys: &[&str]| {
        keys.iter()
            .find_map(|key| item.get(*key).filter(|v| !v.is_null()))
    };
    let args = match kind {
        "commandExecution" => json!({"command":item["command"],"cwd":item["cwd"]}),
        "fileChange" => json!({"paths":item["changes"].as_array().into_iter().flatten()
            .filter_map(|change|change["path"].as_str()).collect::<Vec<_>>()}),
        "webSearch" => web_search_args(item),
        "sleep" => json!({"duration_ms":item["durationMs"]}),
        _ => first(&["arguments", "query", "path", "prompt", "action"])
            .cloned()
            .unwrap_or_default(),
    };
    let failed = !item["error"].is_null()
        || !item["failure"].is_null()
        || item["success"] == false
        || item["result"]["isError"] == true
        || item["exitCode"].as_i64().is_some_and(|code| code != 0);
    let status = match item["status"].as_str() {
        Some(s @ ("failed" | "declined" | "cancelled")) => s,
        Some("interrupted") => "cancelled",
        _ if failed => "failed",
        _ if done => "completed",
        _ => "in_progress",
    };
    let mut patch = json!({"status":status,"tool":name,"kind":kind,"server":item["server"],"arguments":args,
        "exit_code":item["exitCode"],"duration_ms":item["durationMs"],"changes":item["changes"]});
    tool_details(&mut patch, item);
    if kind == "imageGeneration"
        && !failed
        && let Some(data) = item["result"].as_str().filter(|s| !s.is_empty())
    {
        patch["content"] = json!([inline_image(data)]);
    } else if let Some(output) = first(&[
        "error",
        "failure",
        "result",
        "contentItems",
        "aggregatedOutput",
        "agentsStates",
        "results",
        "savedPath",
        "fileId",
        "revisedPrompt",
    ]) {
        patch["output"] = output.clone();
    }
    patch
}

fn web_search_args(item: &Value) -> Value {
    let action = &item["action"];
    let mut map = serde_json::Map::new();
    if let Some(kind) = non_empty_str(&action["type"]) {
        map.insert("action".into(), json!(kind));
    }
    if let Some(url) = non_empty_str(&action["url"]) {
        map.insert("url".into(), json!(url));
    }
    if let Some(pattern) = non_empty_str(&action["pattern"]) {
        map.insert("pattern".into(), json!(pattern));
    }
    let queries: Vec<&str> = action["queries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(non_empty_str)
        .collect();
    if let Some(query) = non_empty_str(&action["query"])
        .or_else(|| non_empty_str(&item["query"]))
        .or_else(|| queries.first().copied())
        && map.get("url").and_then(Value::as_str) != Some(query)
        && !map.contains_key("pattern")
    {
        map.insert("query".into(), json!(query));
    }
    if queries.len() > 1 {
        map.insert("queries".into(), json!(queries));
    }
    if map.is_empty() {
        Value::Null
    } else {
        Value::Object(map)
    }
}

fn non_empty_str(v: &Value) -> Option<&str> {
    v.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn tool_details(patch: &mut Value, item: &Value) {
    for field in [
        "processId",
        "commandActions",
        "namespace",
        "source",
        "receiverThreadIds",
        "action",
        "savedPath",
        "generationId",
        "fileId",
        "revisedPrompt",
        "inputImages",
    ] {
        if !item[field].is_null() {
            patch["detail"][field] = item[field].clone();
        }
    }
}

fn inline_image(value: &str) -> Value {
    let (mime, data) = value
        .strip_prefix("data:")
        .and_then(|s| s.split_once(";base64,"))
        .unwrap_or_else(|| {
            let mime = if value.starts_with("/9j/") {
                "image/jpeg"
            } else if value.starts_with("UklGR") {
                "image/webp"
            } else {
                "image/png"
            };
            (mime, value)
        });
    json!({"type":"image","mimeType":mime,"data":data})
}

fn summary(tx: &Events, id: &str, text: &str) {
    if !text.is_empty() {
        let _ = tx.send(json!({"type":"thinking","kind":"summary","item_id":id,"detail":text}));
    }
}

fn rate_limits(tx: &Events, p: &Value) {
    let windows = crate::usage_parse::parse_jsonrpc_rate_limits_windows(p);
    if windows.is_empty() {
        turn::activity(tx, "rate_limits", p);
    } else {
        let _ = tx.send(json!({"type":"rate_limits","windows":windows}));
    }
}

fn counters(v: &Value) -> Value {
    if !v.is_object() {
        return Value::Null;
    }
    let read = |a: &str, b: &str| v[a].as_u64().or_else(|| v[b].as_u64()).unwrap_or(0);
    let reasoning = read("reasoningOutputTokens", "reasoning_tokens");
    json!({"input_tokens":read("inputTokens","input_tokens"),
        "cached_input_tokens":read("cachedInputTokens","cached_input_tokens"),
        "cache_write_tokens":read("cacheWriteInputTokens","cache_write_tokens"),
        "output_tokens":read("outputTokens","output_tokens").saturating_sub(reasoning),
        "reasoning_tokens":reasoning})
}

fn context_snapshot(p: &Value) -> Option<(u64, Option<u64>)> {
    let usage = p.get("tokenUsage").unwrap_or(p);
    let last = usage.get("last").or_else(|| p.get("usage")).unwrap_or(p);
    let used = last["totalTokens"]
        .as_u64()
        .or_else(|| last["inputTokens"].as_u64())
        .or_else(|| last["input_tokens"].as_u64())?;
    let window = usage["modelContextWindow"]
        .as_u64()
        .or_else(|| p["contextWindow"].as_u64())
        .or_else(|| p["context_window"].as_u64());
    Some((used, window))
}

fn emit_usage(tx: &Events, thread: &str, p: &Value, baseline: Value) {
    if p.is_null() {
        return;
    }
    let usage = p.get("tokenUsage").unwrap_or(p);
    let last = counters(usage.get("last").or_else(|| p.get("usage")).unwrap_or(p));
    let mut frame = counters(&usage["total"]);
    if frame.is_null() {
        frame = last.clone();
    } else {
        frame["token_scope"] = json!("session");
        frame["token_baseline"] = baseline;
        frame["last"] = last.clone();
    }
    frame["external_session_id"] = json!(thread);
    if let Some((used, window)) = context_snapshot(p) {
        frame["context_used"] = json!(used);
        frame["context_window"] = json!(window);
    }
    frame["type"] = json!("usage");
    let _ = tx.send(frame);
}

fn activity(tx: &Events, method: &str, p: &Value) {
    if method == "thread/started" {
        turn::activity(
            tx,
            "session_info",
            &json!({"id":p["thread"]["id"],"title":p["thread"]["name"]}),
        );
    } else if method == "thread/goal/updated" || method == "thread/goal/cleared" {
        turn::activity(tx, "goal", &p["goal"]);
    } else if method == "hook/started" || method == "hook/completed" {
        turn::activity(tx, "hook", &p["run"]);
    } else if method == "thread/name/updated" {
        turn::activity(tx, "session_info", &json!({"title":p["threadName"]}));
    } else if let Some(kind) = category(method) {
        turn::activity(tx, kind, &json!({"method":method,"params":p}));
    } else if !unsubscribed(method) {
        turn::unknown(tx, method);
    }
}

fn category(method: &str) -> Option<&'static str> {
    match method {
        "turn/diff/updated" => Some("diff"),
        "turn/plan/updated" | "item/plan/delta" => Some("plan"),
        "model/rerouted" | "model/verification" | "model/safetyBuffering/updated" => Some("model"),
        "warning"
        | "guardianWarning"
        | "deprecationNotice"
        | "configWarning"
        | "windows/worldWritableWarning" => Some("notice"),
        "turn/moderationMetadata" => Some("annotation"),
        "thread/compacted" => Some("compaction"),
        "item/autoApprovalReview/started"
        | "item/autoApprovalReview/completed"
        | "autoApprovalReview/strictReviewRequired" => Some("review"),
        "serverRequest/resolved" => Some("request_resolved"),
        "thread/queue/changed" => Some("queue"),
        "modelProvider/authRecoveryStarted"
        | "modelProvider/authRecoveryCompleted"
        | "account/updated"
        | "account/login/completed"
        | "account/gatewayOAuth/changed"
        | "mcpServer/oauthLogin/completed" => Some("authentication"),
        "mcpServer/startupStatus/updated" | "mcpServer/event/stream/notification" => {
            Some("integration")
        }
        "thread/reverted"
        | "thread/status/changed"
        | "thread/archived"
        | "thread/deleted"
        | "thread/closed"
        | "thread/unarchived"
        | "thread/readState/changed"
        | "thread/section/changed"
        | "thread/attachment/updated"
        | "thread/project/updated"
        | "thread/environment/connected"
        | "thread/environment/disconnected" => Some("session_info"),
        "thread/settings/updated"
        | "skills/changed"
        | "app/list/updated"
        | "fs/changed"
        | "project/changed"
        | "remoteControl/status/changed"
        | "windowsSandbox/setupCompleted" => Some("configuration"),
        _ => None,
    }
}

fn unsubscribed(method: &str) -> bool {
    matches!(
        method,
        "thread/prediction/updated"
            | "thread/sample/textDelta"
            | "command/exec/outputDelta"
            | "process/outputDelta"
            | "process/exited"
            | "thread/search/partial"
            | "externalAgentConfig/import/progress"
            | "externalAgentConfig/import/completed"
            | "fuzzyFileSearch/sessionUpdated"
            | "fuzzyFileSearch/sessionCompleted"
            | "thread/realtime/started"
            | "thread/realtime/itemAdded"
            | "thread/realtime/item/started"
            | "thread/realtime/item/transcript/delta"
            | "thread/realtime/item/completed"
            | "thread/realtime/transcript/delta"
            | "thread/realtime/transcript/done"
            | "thread/realtime/outputAudio/delta"
            | "thread/realtime/sdp"
            | "thread/realtime/error"
            | "thread/realtime/closed"
    )
}
