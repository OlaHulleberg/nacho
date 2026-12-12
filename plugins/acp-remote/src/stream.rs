use nacho_contracts::acp_remote::AcpMcpBinding;
use nacho_contracts::topics;
use nacho_contracts::usage::{UsageLimitWindow, UsageRecord};
use serde_json::{Value, json};

use crate::host::{Host, HostError};
use crate::manifest::MCP_TOKENS_NAMESPACE;
use crate::store;
use crate::usage;

pub(crate) async fn mint_mcp_binding<H: Host>(
    host: &H,
    base_url: Option<&str>,
    session_id: &str,
) -> Option<AcpMcpBinding> {
    let base = base_url.map(str::trim).filter(|s| !s.is_empty())?;
    let token = generate_turn_token()?;
    if store::put(host, MCP_TOKENS_NAMESPACE, &token, &session_id.to_owned())
        .await
        .is_err()
    {
        return None;
    }
    Some(AcpMcpBinding {
        url: format!("{}/sessions/{session_id}/mcp", base.trim_end_matches('/')),
        token,
        server_name: "nacho".to_owned(),
    })
}

pub(crate) async fn revoke_mcp_binding<H: Host>(host: &H, binding: &Option<AcpMcpBinding>) {
    if let Some(binding) = binding {
        let _ = store::delete(host, MCP_TOKENS_NAMESPACE, &binding.token).await;
    }
}

pub(crate) struct SseContext<'a> {
    pub session_id: &'a str,
    pub turn_id: u64,
    pub host_id: &'a str,
    pub harness_id: &'a str,
    pub harness_label: &'a str,
    pub model: &'a str,
    pub emit_deltas: bool,
}

pub(crate) struct SseTurnOutcome {
    pub answer: String,
    pub external_session_id: Option<String>,
}

pub(crate) async fn parse_and_emit_sse<H: Host>(
    host: &H,
    ctx: &SseContext<'_>,
    body: &str,
) -> Result<SseTurnOutcome, HostError> {
    let mut accumulated = String::new();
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
        if let Some((answer, ext_id)) =
            handle_sse_value(host, ctx, &value, &mut accumulated).await?
        {
            saw_done = true;
            final_answer = answer;
            if ext_id.is_some() {
                external_session_id = ext_id;
            }
        }
    }
    if !saw_done && accumulated.trim().is_empty() {
        return Err(HostError::new(
            "acp_stream_incomplete",
            "ACP proxy stream closed before completion",
        ));
    }
    Ok(SseTurnOutcome {
        answer: final_answer.unwrap_or(accumulated),
        external_session_id,
    })
}

async fn handle_sse_value<H: Host>(
    host: &H,
    ctx: &SseContext<'_>,
    value: &Value,
    accumulated: &mut String,
) -> Result<Option<(Option<String>, Option<String>)>, HostError> {
    match value.get("type").and_then(Value::as_str) {
        Some("delta") => {
            if let Some(delta) = value.get("text").and_then(Value::as_str) {
                accumulated.push_str(delta);
                if ctx.emit_deltas {
                    emit_best_effort(
                        host,
                        topics::AGENT_DELTA,
                        json!({ "session_id": ctx.session_id, "delta": delta }),
                    )
                    .await;
                }
            }
            Ok(None)
        }
        Some("thinking" | "tool_call" | "tool_result") => {
            emit_activity_event(host, ctx.session_id, ctx.turn_id, value).await;
            Ok(None)
        }
        Some("usage") => {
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
            let msg = value
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("Remote ACP turn failed");
            Err(HostError::new("acp_remote_turn", msg))
        }
        _ => Ok(None),
    }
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

async fn emit_usage_record<H: Host>(host: &H, ctx: &SseContext<'_>, value: &Value) {
    let model = value
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(ctx.model);
    let record = UsageRecord {
        timestamp_ms: usage::now_ms(),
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

fn generate_turn_token() -> Option<String> {
    let bytes = random_bytes_32()?;
    let mut out = String::with_capacity(5 + 64);
    out.push_str("nmcp_");
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    Some(out)
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn random_bytes_32() -> Option<[u8; 32]> {
    let mut buf = [0_u8; 32];
    getrandom::fill(&mut buf).ok()?;
    Some(buf)
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn random_bytes_32() -> Option<[u8; 32]> {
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
