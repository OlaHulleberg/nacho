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
}

pub(crate) struct SseTurnOutcome {
    pub answer: String,
    pub external_session_id: Option<String>,
    pub prompt_tokens: Option<u32>,
    pub context_window: Option<u32>,
}

#[derive(Default)]
struct SseAccum {
    text: String,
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
        if self.flushed.is_empty() {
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
            if ext_id.is_some() {
                external_session_id = ext_id;
            }
        }
    }
    if !saw_done {
        return Err(HostError::new(
            "acp_stream_incomplete",
            "ACP proxy stream closed before completion",
        ));
    }
    let prompt_tokens = acc.prompt_tokens;
    let context_window = acc.context_window;
    Ok(SseTurnOutcome {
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
    match value.get("type").and_then(Value::as_str) {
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
        Some("thinking" | "tool_call" | "tool_result") => {
            if value.get("type").and_then(Value::as_str) == Some("tool_call") {
                acc.flush_segment(None);
            }
            emit_activity_event(host, ctx.session_id, ctx.turn_id, value).await;
            Ok(None)
        }
        Some("usage") => {
            record_context_usage(value, acc);
            emit_usage_record(host, ctx, value).await;
            Ok(None)
        }
        Some("rate_limits") => {
            if let Some(raw_windows) = value.get("windows")
                && let Ok(windows) =
                    serde_json::from_value::<Vec<UsageLimitWindow>>(raw_windows.clone())
            {
                usage::record_passive_limits(host, ctx.host_id, ctx.harness_id, windows).await;
            }
            Ok(None)
        }
        Some("done") => {
            let answer = value
                .get("answer")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let ext_id = value
                .get("external_session_id")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned);
            Ok(Some((answer, ext_id)))
        }
        Some("error") => {
            remember_error_session(host, ctx, value).await;
            Err(sse_error(value))
        }
        _ => Ok(None),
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
    let field = |k: &str| value.get(k).cloned().unwrap_or(Value::Null);
    match value.get("type").and_then(Value::as_str) {
        Some("thinking") => {
            emit_best_effort(
                host,
                topics::AGENT_THINKING,
                json!({ "session_id": session_id, "turn_id": turn_id, "detail": field("detail") }),
            )
            .await;
        }
        Some("tool_call") => {
            emit_best_effort(
                host,
                topics::AGENT_TOOL_CALL,
                json!({ "session_id": session_id, "tool": field("tool"), "arguments": field("arguments") }),
            )
            .await;
        }
        Some("tool_result") => {
            emit_best_effort(
                host,
                topics::AGENT_TOOL_RESULT,
                json!({ "session_id": session_id, "tool": field("tool"), "output": field("output") }),
            )
            .await;
        }
        _ => {}
    }
}

fn record_context_usage(value: &Value, acc: &mut SseAccum) {
    let input = value.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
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
            let total = if input >= cached.saturating_add(cache_write) {
                input
            } else {
                input.saturating_add(cached).saturating_add(cache_write)
            };
            (total > 0).then_some(total)
        })
        .and_then(|v| u32::try_from(v).ok());
    if prompt.is_some() {
        acc.prompt_tokens = prompt;
    }
    let window = value
        .get("context_window")
        .and_then(Value::as_u64)
        .filter(|&v| v > 0)
        .and_then(|v| u32::try_from(v).ok());
    if window.is_some() {
        acc.context_window = window;
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_usage_prefers_explicit_values_and_handles_split_and_total_inputs() {
        let mut explicit = SseAccum::default();
        record_context_usage(
            &json!({
                "input_tokens": 2_203,
                "cached_input_tokens": 38_464,
                "context_used": 41_000,
                "context_window": 131_072
            }),
            &mut explicit,
        );
        assert_eq!(explicit.prompt_tokens, Some(41_000));
        assert_eq!(explicit.context_window, Some(131_072));

        let mut split = SseAccum::default();
        record_context_usage(
            &json!({ "input_tokens": 2_203, "cached_input_tokens": 38_464, "cache_write_tokens": 0 }),
            &mut split,
        );
        assert_eq!(split.prompt_tokens, Some(40_667));

        let mut total = SseAccum::default();
        record_context_usage(
            &json!({ "input_tokens": 87_030, "cached_input_tokens": 75_776, "cache_write_tokens": 0 }),
            &mut total,
        );
        assert_eq!(total.prompt_tokens, Some(87_030));
    }

    #[test]
    fn resolve_answer_returns_only_final_segment_for_new_and_legacy_proxies() {
        let mut modern = SseAccum::default();
        modern.flushed.push("Inspecting workspace.".to_owned());
        modern.text.push_str("Saved ocean ASCII art.");
        assert_eq!(
            modern.resolve_answer(Some("Saved ocean ASCII art.".to_owned())),
            "Saved ocean ASCII art."
        );

        let mut legacy = SseAccum::default();
        legacy.flushed.push("Inspecting workspace.".to_owned());
        legacy.text.push_str("Saved ocean ASCII art.");
        assert_eq!(
            legacy.resolve_answer(Some(
                "Inspecting workspace.\n\nSaved ocean ASCII art.".to_owned()
            )),
            "Saved ocean ASCII art."
        );

        let mut no_trailing = SseAccum::default();
        no_trailing.flushed.push("Inspecting workspace.".to_owned());
        assert_eq!(
            no_trailing.resolve_answer(Some("Inspecting workspace.".to_owned())),
            ""
        );
    }
}
