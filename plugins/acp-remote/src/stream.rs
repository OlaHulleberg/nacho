use nacho_contracts::acp_remote::AcpMcpBinding;
use nacho_contracts::topics;
use nacho_contracts::usage::{UsageLimitWindow, UsageRecord};
use serde_json::{Value, json};

use crate::host::{Host, HostError};
use crate::manifest::MCP_TOKENS_NAMESPACE;
use crate::store;
use crate::usage;

pub(crate) fn mcp_endpoint_url(
    base: &str,
    session_id: &str,
    root_session_id: Option<&str>,
) -> String {
    let base = base.trim_end_matches('/');
    let root = root_session_id
        .map(str::trim)
        .filter(|root| !root.is_empty());
    match root {
        Some(root) if root != session_id => {
            format!("{base}/sessions/{root}/mcp?child={session_id}")
        }
        _ => format!("{base}/sessions/{session_id}/mcp"),
    }
}

pub(crate) async fn mint_mcp_binding<H: Host>(
    host: &H,
    base_url: Option<&str>,
    session_id: &str,
    root_session_id: Option<&str>,
    operation_id: &str,
) -> Option<AcpMcpBinding> {
    let base = base_url.map(str::trim).filter(|s| !s.is_empty())?;
    let token = generate_turn_token(operation_id)?;
    if store::put(host, MCP_TOKENS_NAMESPACE, &token, &session_id.to_owned())
        .await
        .is_err()
    {
        return None;
    }
    Some(AcpMcpBinding {
        url: mcp_endpoint_url(base, session_id, root_session_id),
        token,
        server_name: "nacho".to_owned(),
    })
}

pub(crate) struct SseContext<'a> {
    pub session_id: &'a str,
    pub turn_id: u64,
    pub host_id: &'a str,
    pub harness_id: &'a str,
    pub harness_label: &'a str,
    pub model: &'a str,
    pub resumed: Option<&'a str>,
}

pub(crate) struct SseTurnOutcome {
    pub stop: Option<nacho_contracts::agent::TurnStop>,
    pub answer: String,
    pub external_session_id: Option<String>,
    pub prompt_tokens: Option<u32>,
    pub context_window: Option<u32>,
}

#[derive(Default)]
struct SseAccum {
    text: String,
    stop: Option<nacho_contracts::agent::TurnStop>,
    explicit_tail: bool,
    flushed: Vec<String>,
    prompt_tokens: Option<u32>,
    context_window: Option<u32>,
}

impl SseAccum {
    fn flush_segment(&mut self, explicit: Option<&str>) {
        let buffered = std::mem::take(&mut self.text);
        let segment = explicit
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
            .unwrap_or(buffered);
        if !segment.trim().is_empty() {
            self.flushed.push(segment);
        }
    }

    fn resolve_answer(self, final_answer: Option<String>) -> String {
        if self.explicit_tail || self.flushed.is_empty() {
            return final_answer.unwrap_or(self.text);
        }
        if !self.text.trim().is_empty() {
            return match final_answer {
                Some(ans) if !starts_with_flushed(&ans, &self.flushed) => ans,
                _ => self.text,
            };
        }
        match final_answer {
            Some(ans) if !ans.trim().is_empty() && !starts_with_flushed(&ans, &self.flushed) => ans,
            _ => String::new(),
        }
    }
}

fn starts_with_flushed(answer: &str, flushed: &[String]) -> bool {
    let trimmed = answer.trim();
    flushed
        .first()
        .map(|seg| seg.trim())
        .filter(|seg| !seg.is_empty())
        .is_some_and(|first| trimmed.starts_with(first))
}

pub(crate) async fn parse_and_emit_sse<H: Host>(
    host: &H,
    ctx: &SseContext<'_>,
    body: &str,
) -> Result<SseTurnOutcome, HostError> {
    let mut acc = SseAccum::default();
    let mut final_answer: Option<String> = None;
    let mut external_session_id: Option<String> = None;
    let mut saw_done = false;
    for line in body.lines() {
        let Some(data) = line.trim().strip_prefix("data:") else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<Value>(data.trim()) else {
            continue;
        };
        if let Some((answer, ext_id)) = handle_sse_value(host, ctx, &value, &mut acc).await? {
            saw_done = true;
            final_answer = answer;
            external_session_id = ext_id;
            break;
        }
    }
    if !saw_done && store::get::<bool, _>(host, "loop_cancel", ctx.session_id).await? == Some(true)
    {
        acc.stop = Some(nacho_contracts::agent::TurnStop {
            reason: "cancelled".into(),
            message: "Stopped.".into(),
            retryable: false,
        });
    } else if !saw_done {
        return Err(HostError::new(
            "acp_stream_incomplete",
            "ACP proxy stream closed before completion",
        ));
    }
    let prompt_tokens = acc.prompt_tokens;
    let context_window = acc.context_window;
    Ok(SseTurnOutcome {
        stop: acc.stop.take(),
        answer: acc.resolve_answer(final_answer),
        external_session_id,
        prompt_tokens,
        context_window,
    })
}

async fn handle_sse_value<H: Host>(
    host: &H,
    ctx: &SseContext<'_>,
    value: &Value,
    acc: &mut SseAccum,
) -> Result<Option<(Option<String>, Option<String>)>, HostError> {
    if value["seq"].is_u64() && value["operation_id"].is_string() {
        project_frame(host, ctx, value).await;
    }
    match value.get("type").and_then(Value::as_str) {
        Some("assistant_snapshot") => {
            if let Some(text) = value["text"].as_str() {
                acc.text = text.to_owned();
            }
            Ok(None)
        }
        Some("delta") => {
            if let Some(delta) = value.get("text").and_then(Value::as_str) {
                acc.text.push_str(delta);
            }
            Ok(None)
        }
        Some("assistant_segment") => {
            acc.flush_segment(value.get("text").and_then(Value::as_str));
            Ok(None)
        }
        Some("thinking") if value["kind"] == "raw" => Ok(None),
        Some("thinking" | "tool_call" | "tool_update" | "tool_result") => {
            if value["type"] == "tool_call"
                && value["parent_id"].is_null()
                && value["seq"].is_null()
            {
                acc.flush_segment(None);
            }
            emit_activity_event(host, ctx.session_id, ctx.turn_id, value).await;
            Ok(None)
        }
        Some("compacted") => {
            acc.prompt_tokens = None;
            Ok(None)
        }
        Some("context_updated") => {
            record_context(acc, value, value["prompt_tokens"].as_u64());
            Ok(None)
        }
        Some("usage") => {
            record_context_usage(value, acc);
            emit_usage(host, ctx, value).await;
            Ok(None)
        }
        Some("rate_limits") => {
            record_rate_limits(host, ctx, value).await;
            Ok(None)
        }
        Some("done" | "error") if value["stop_reason"].is_string() || value["type"] == "done" => {
            Ok(Some(terminal(value, acc)))
        }
        Some("error") => {
            remember_error_session(host, ctx, value).await;
            Err(sse_error(value))
        }
        _ => Ok(None),
    }
}

fn terminal(value: &Value, acc: &mut SseAccum) -> (Option<String>, Option<String>) {
    if let Some(reason) = value["stop_reason"].as_str() {
        acc.explicit_tail = true;
        if reason != "end_turn" || value["type"] == "error" {
            acc.stop = Some(nacho_contracts::agent::TurnStop {
                reason: reason.into(),
                message: value["message"].as_str().unwrap_or(reason).into(),
                retryable: value["retryable"] == true,
            });
        }
    }
    let answer = value["answer"].as_str().map(str::to_owned);
    let ext_id = value["external_session_id"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned);
    (answer, ext_id)
}

async fn record_rate_limits<H: Host>(host: &H, ctx: &SseContext<'_>, value: &Value) {
    if let Some(raw_windows) = value.get("windows")
        && let Ok(windows) = serde_json::from_value::<Vec<UsageLimitWindow>>(raw_windows.clone())
    {
        usage::record_passive_limits(host, ctx.host_id, ctx.harness_id, windows).await;
    }
}

async fn emit_usage<H: Host>(host: &H, ctx: &SseContext<'_>, value: &Value) {
    match crate::usage_delta::records(host, ctx, value).await {
        Ok(records) => {
            for record in records {
                emit_usage_record(host, ctx, &record).await;
            }
        }
        Err(_) => {
            let mut warning = json!({"type":"activity","kind":"notice","event_kind":"agent_activity",
                "turn_id":ctx.turn_id,"data":{"severity":"warning","title":"Usage could not be recorded for this turn."}});
            warning["seq"] = value["seq"].clone();
            warning["operation_id"] = value["operation_id"].clone();
            project_frame(host, ctx, &warning).await;
        }
    }
}

async fn project_frame<H: Host>(host: &H, ctx: &SseContext<'_>, frame: &Value) {
    if frame["type"] == "input_delivery" {
        let mut receipt = frame.clone();
        receipt["session_id"] = json!(ctx.session_id);
        emit_best_effort(host, topics::AGENT_INPUT_DELIVERY, receipt).await;
    } else if let Some(
        kind @ ("assistant_message"
        | "context_updated"
        | "reasoning_summary"
        | "agent_activity"
        | "tool_call"
        | "tool_update"
        | "tool_result"
        | "compacted"
        | "compaction_failed"
        | "compaction_cancelled"),
    ) = frame["event_kind"].as_str()
    {
        let req = json!({"session_id":ctx.session_id,"kind":kind,"payload":frame});
        let _ = host
            .call(nacho_contracts::services::SESSION, "append_event", req)
            .await;
    }
}

fn sse_error(value: &Value) -> HostError {
    let msg = value
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("Remote ACP turn failed");
    let code = if msg
        .to_ascii_lowercase()
        .contains("proxy operation interrupted")
    {
        "acp_host_interrupted"
    } else {
        "acp_remote_turn"
    };
    HostError::new(code, msg)
}

async fn remember_error_session<H: Host>(host: &H, ctx: &SseContext<'_>, value: &Value) {
    let Some(ext_id) = value
        .get("external_session_id")
        .and_then(Value::as_str)
        .filter(|id| !id.trim().is_empty())
    else {
        return;
    };
    crate::api::remember_external_session_id(host, ctx.session_id, ctx.harness_id, ext_id).await;
}

async fn emit_activity_event<H: Host>(host: &H, session_id: &str, turn_id: u64, value: &Value) {
    if value["source"] == "session_mcp" {
        return;
    }
    let topic = match value["type"].as_str() {
        Some("thinking") => topics::AGENT_THINKING,
        Some("tool_call") => topics::AGENT_TOOL_CALL,
        Some("tool_result") => topics::AGENT_TOOL_RESULT,
        _ => return,
    };
    let mut event = value.clone();
    event["session_id"] = json!(session_id);
    event["turn_id"] = json!(turn_id);
    emit_best_effort(host, topic, event).await;
}

fn record_context_usage(value: &Value, acc: &mut SseAccum) {
    let input = value
        .get("input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cached = value
        .get("cached_input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_write = value
        .get("cache_write_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let prompt = value
        .get("context_used")
        .and_then(Value::as_u64)
        .filter(|&v| v > 0)
        .or_else(|| {
            if value["token_scope"] == "session" {
                return None;
            }
            let total = if input >= cached.saturating_add(cache_write) {
                input
            } else {
                input.saturating_add(cached).saturating_add(cache_write)
            };
            (total > 0).then_some(total)
        });
    record_context(acc, value, prompt);
}

fn record_context(acc: &mut SseAccum, value: &Value, tokens: Option<u64>) {
    let window = value["context_window"].as_u64();
    let positive = |n| u32::try_from(n).ok().filter(|&v| v > 0);
    acc.prompt_tokens = tokens.and_then(positive).or(acc.prompt_tokens);
    acc.context_window = window.and_then(positive).or(acc.context_window);
}

async fn emit_usage_record<H: Host>(host: &H, ctx: &SseContext<'_>, value: &Value) {
    let model = value
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(ctx.model);
    let record = UsageRecord {
        timestamp_ms: crate::updates::now_epoch_ms(),
        session_id: ctx.session_id.to_owned(),
        turn_id: ctx.turn_id,
        host_id: ctx.host_id.to_owned(),
        provider_id: format!("acp_{}", ctx.harness_id),
        provider_label: Some(ctx.harness_label.to_owned()),
        model: model.to_owned(),
        input_tokens: value
            .get("input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        cached_input_tokens: value
            .get("cached_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        cache_write_tokens: value
            .get("cache_write_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        output_tokens: value
            .get("output_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        reasoning_tokens: value
            .get("reasoning_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        reported_cost_usd: value.get("reported_cost_usd").and_then(Value::as_f64),
    };
    if let Ok(encoded) = serde_json::to_value(&record) {
        emit_best_effort(host, topics::USAGE_RECORDED, encoded).await;
    }
}

async fn emit_best_effort<H: Host>(host: &H, topic: &str, data: Value) {
    let _ = host.emit(topic, data).await;
}

fn generate_turn_token(operation_id: &str) -> Option<String> {
    let bytes = random_bytes_32()?;
    let mut out = format!("nmcp_{operation_id}_");
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    Some(out)
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn random_bytes_32() -> Option<[u8; 32]> {
    let mut buf = [0_u8; 32];
    getrandom::fill(&mut buf).ok()?;
    Some(buf)
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) fn random_bytes_32() -> Option<[u8; 32]> {
    use js_sys::{Array, Function, Reflect, Uint8Array};
    use wasm_bindgen::{JsCast, JsValue};

    let global = js_sys::global();
    let crypto = Reflect::get(&global, &JsValue::from_str("crypto")).ok()?;
    let func = Reflect::get(&crypto, &JsValue::from_str("getRandomValues"))
        .ok()?
        .dyn_into::<Function>()
        .ok()?;
    let arr = Uint8Array::new_with_length(32);
    let _ = func.apply(&crypto, &Array::of1(&arr)).ok()?;
    let mut buf = [0_u8; 32];
    arr.copy_to(&mut buf);
    Some(buf)
}

impl SseTurnOutcome {
    pub fn paused(&self) -> bool {
        self.stop
            .as_ref()
            .is_some_and(|s| s.reason == "paused_for_update")
    }
}
