use std::collections::BTreeSet;
use std::time::Duration;

use nacho_contracts::acp_remote::{
    AcpDiscoveredCatalog, AcpDiscoveredModel, AcpHarnessProfile, AcpModelDiscovery,
};
use nacho_contracts::llm::ReasoningEffort;
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::probe_pool::{ProbeError, ProbeProtocol, ProbeSpec, WarmProbeProcess};
use crate::state::ProxyState;

const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(60);

pub(crate) async fn discover_models(
    state: &ProxyState,
    harness: &AcpHarnessProfile,
    force: bool,
) -> Result<AcpDiscoveredCatalog, String> {
    let guard = crate::readiness::ready_command(state, harness).await?;
    let task_state = state.clone();
    let task_harness = harness.clone();
    state
        .probe_cache
        .get_or_fetch_models(harness, force, move || async move {
            let _guard = guard;
            discover_models_live(&task_state, &task_harness).await
        })
        .await
}

async fn discover_models_live(
    state: &ProxyState,
    harness: &AcpHarnessProfile,
) -> Result<AcpDiscoveredCatalog, String> {
    match &harness.launch.model_discovery {
        AcpModelDiscovery::AcpSession => discover_acp_session(state, harness).await,
        AcpModelDiscovery::ControlInitialize { args } => {
            discover_control_initialize(state, harness, args).await
        }
        AcpModelDiscovery::JsonRpcModelList { args } => {
            discover_jsonrpc_model_list(state, harness, args).await
        }
    }
}

async fn discover_acp_session(
    state: &ProxyState,
    harness: &AcpHarnessProfile,
) -> Result<AcpDiscoveredCatalog, String> {
    let mut args = harness.launch.base_args.clone();
    args.extend(harness.args.iter().cloned());
    let spec = ProbeSpec {
        harness,
        protocol: ProbeProtocol::AcpStdio,
        args: &args,
        timeout: DISCOVERY_TIMEOUT,
    };
    state
        .probe_pool
        .run(spec, |proc, _reused| {
            Box::pin(async move {
                let req_id = proc.next_id();
                let create = json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "method": "session/new",
                    "params": {
                        "cwd": std::env::temp_dir().to_string_lossy().into_owned(),
                        "mcpServers": []
                    },
                });
                proc.write_line(&create).await?;
                let resp = proc
                    .wait_matching(DISCOVERY_TIMEOUT, "model discovery", |v| {
                        v.get("id").and_then(Value::as_u64) == Some(req_id)
                    })
                    .await?;
                if let Some(err) = resp.get("error") {
                    return Err(ProbeError::Application(format!("ACP session/new failed: {err}")));
                }
                let result = resp.get("result").cloned().unwrap_or(Value::Null);
                let catalog = parse_acp_session_catalog(&result);
                if let Some(sid) = result.get("sessionId").and_then(Value::as_str) {
                    proc.fire_and_forget_acp_cleanup(sid).await;
                }
                Ok(catalog)
            })
        })
        .await
}

async fn discover_control_initialize(
    state: &ProxyState,
    harness: &AcpHarnessProfile,
    args: &[String],
) -> Result<AcpDiscoveredCatalog, String> {
    let spec = ProbeSpec {
        harness,
        protocol: ProbeProtocol::ControlStream,
        args,
        timeout: DISCOVERY_TIMEOUT,
    };
    state
        .probe_pool
        .run(spec, |proc, reused| {
            Box::pin(async move {
                if !reused
                    && let Some(init) = proc.init_payload.as_ref()
                {
                    return Ok(parse_control_initialize_catalog(init));
                }
                let req_id = format!("nacho-models-{}", proc.next_id());
                let req = json!({
                    "type": "control_request",
                    "request_id": req_id,
                    "request": { "subtype": "initialize" },
                });
                proc.write_line(&req).await?;
                let resp = proc
                    .wait_matching(DISCOVERY_TIMEOUT, "model discovery", |v| {
                        v.get("type").and_then(Value::as_str) == Some("control_response")
                            && v.pointer("/response/request_id").and_then(Value::as_str)
                                == Some(req_id.as_str())
                    })
                    .await?;
                if resp.pointer("/response/subtype").and_then(Value::as_str) == Some("error") {
                    let msg = resp
                        .pointer("/response/error")
                        .and_then(Value::as_str)
                        .unwrap_or("control initialize failed");
                    return Err(ProbeError::Transport(msg.to_owned()));
                }
                proc.init_payload = Some(resp.clone());
                proc.init_observed_at = Some(Instant::now());
                Ok(parse_control_initialize_catalog(&resp))
            })
        })
        .await
}

const MODEL_LIST_PAGE_LIMIT: u64 = 100;
const MAX_MODEL_LIST_PAGES: usize = 10;

async fn discover_jsonrpc_model_list(
    state: &ProxyState,
    harness: &AcpHarnessProfile,
    args: &[String],
) -> Result<AcpDiscoveredCatalog, String> {
    let spec = ProbeSpec {
        harness,
        protocol: ProbeProtocol::JsonRpcServer,
        args,
        timeout: DISCOVERY_TIMEOUT,
    };
    state
        .probe_pool
        .run(spec, |proc, _reused| {
            Box::pin(fetch_all_jsonrpc_model_pages(proc))
        })
        .await
}

async fn fetch_all_jsonrpc_model_pages(
    proc: &mut WarmProbeProcess,
) -> Result<AcpDiscoveredCatalog, ProbeError> {
    let mut seen_ids = BTreeSet::new();
    let mut seen_cursors = BTreeSet::new();
    let mut models = Vec::new();
    let mut cursor: Option<String> = None;
    for page in 0..MAX_MODEL_LIST_PAGES {
        let params = build_model_list_params(cursor.as_deref());
        let resp = send_model_list_request(proc, params, page == 0).await?;
        let result = resp.get("result").cloned().unwrap_or(Value::Null);
        let next_cursor = append_jsonrpc_model_list_page(&result, &mut seen_ids, &mut models);
        let Some(cur) = next_cursor.filter(|c| seen_cursors.insert(c.clone())) else {
            break;
        };
        cursor = Some(cur);
    }
    Ok(AcpDiscoveredCatalog {
        models,
        ..AcpDiscoveredCatalog::default()
    })
}

fn build_model_list_params(cursor: Option<&str>) -> Value {
    match cursor {
        Some(cur) => json!({ "limit": MODEL_LIST_PAGE_LIMIT, "cursor": cur }),
        None => json!({ "limit": MODEL_LIST_PAGE_LIMIT }),
    }
}

async fn send_model_list_request(
    proc: &mut WarmProbeProcess,
    params: Value,
    allow_empty_fallback: bool,
) -> Result<Value, ProbeError> {
    let req_id = proc.next_id();
    let req = json!({ "jsonrpc": "2.0", "id": req_id, "method": "model/list", "params": params });
    proc.write_line(&req).await?;
    let resp = proc
        .wait_matching(DISCOVERY_TIMEOUT, "model discovery", |v| {
            v.get("id").and_then(Value::as_u64) == Some(req_id)
        })
        .await?;
    let Some(err) = resp.get("error") else {
        return Ok(resp);
    };
    if !allow_empty_fallback {
        return Err(ProbeError::Application(format!("model/list failed: {err}")));
    }
    let fallback_id = proc.next_id();
    let fallback =
        json!({ "jsonrpc": "2.0", "id": fallback_id, "method": "model/list", "params": {} });
    proc.write_line(&fallback).await?;
    let fallback_resp = proc
        .wait_matching(DISCOVERY_TIMEOUT, "model discovery", |v| {
            v.get("id").and_then(Value::as_u64) == Some(fallback_id)
        })
        .await?;
    if let Some(fallback_err) = fallback_resp.get("error") {
        return Err(ProbeError::Application(format!(
            "model/list failed: {fallback_err}"
        )));
    }
    Ok(fallback_resp)
}

pub(crate) fn parse_acp_session_catalog(result: &Value) -> AcpDiscoveredCatalog {
    let mut catalog = AcpDiscoveredCatalog::default();
    let config_options = result
        .get("configOptions")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let default_levels = extract_thought_option(config_options, &mut catalog);
    extract_mode_option(result, config_options, &mut catalog);
    extract_model_option(config_options, &default_levels, &mut catalog);
    if catalog.models.is_empty() {
        extract_legacy_acp_models(result, &default_levels, &mut catalog);
    }
    catalog
}

fn extract_thought_option(
    options: &[Value],
    catalog: &mut AcpDiscoveredCatalog,
) -> Vec<ReasoningEffort> {
    let Some(opt) = options.iter().find(|o| {
        let cat = o.get("category").and_then(Value::as_str);
        let id = o.get("id").and_then(Value::as_str);
        cat == Some("thought_level")
            || cat == Some("thinking")
            || matches!(id, Some("thought_level" | "thinking" | "effort" | "reasoning_effort"))
    }) else {
        return Vec::new();
    };
    catalog.thought_config_id = opt.get("id").and_then(Value::as_str).map(str::to_owned);
    let raw: Vec<String> = flatten_select_options(opt)
        .into_iter()
        .filter_map(|item| item.get("value").and_then(Value::as_str).map(str::to_owned))
        .collect();
    parse_effort_list(&raw)
}

pub(crate) fn extract_mode_option(
    result: &Value,
    options: &[Value],
    catalog: &mut AcpDiscoveredCatalog,
) {
    let mut seen = BTreeSet::new();
    if let Some(opt) = options.iter().find(|o| {
        o.get("category").and_then(Value::as_str) == Some("mode")
            || o.get("id").and_then(Value::as_str) == Some("mode")
    }) {
        catalog.mode_config_id = opt.get("id").and_then(Value::as_str).map(str::to_owned);
        for item in flatten_select_options(opt) {
            if let Some(val) = item.get("value").and_then(Value::as_str).filter(|s| !s.is_empty())
                && seen.insert(val.to_owned())
            {
                catalog.available_modes.push(val.to_owned());
            }
        }
    }
    if catalog.available_modes.is_empty()
        && let Some(modes) = result
            .pointer("/modes/availableModes")
            .and_then(Value::as_array)
    {
        for mode in modes {
            if let Some(id) = mode.get("id").and_then(Value::as_str).filter(|s| !s.is_empty())
                && seen.insert(id.to_owned())
            {
                catalog.available_modes.push(id.to_owned());
            }
        }
    }
}

fn extract_model_option(
    options: &[Value],
    default_levels: &[ReasoningEffort],
    catalog: &mut AcpDiscoveredCatalog,
) {
    let Some(opt) = options.iter().find(|o| {
        o.get("category").and_then(Value::as_str) == Some("model")
            || o.get("id").and_then(Value::as_str) == Some("model")
    }) else {
        return;
    };
    catalog.model_config_id = opt.get("id").and_then(Value::as_str).map(str::to_owned);
    let mut seen = BTreeSet::new();
    for item in flatten_select_options(opt) {
        let Some(id) = item
            .get("value")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if !seen.insert(id.to_owned()) {
            continue;
        }
        let label = item
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(id)
            .to_owned();
        let meta_levels = item
            .pointer("/_meta/thinking_levels")
            .or_else(|| item.pointer("/_meta/reasoning_levels"))
            .and_then(Value::as_array)
            .map(|arr| {
                let raw: Vec<String> = arr
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect();
                parse_effort_list(&raw)
            })
            .filter(|v| !v.is_empty());
        catalog.models.push(AcpDiscoveredModel {
            id: id.to_owned(),
            label,
            reasoning_levels: meta_levels.unwrap_or_else(|| default_levels.to_vec()),
        });
    }
}

fn extract_legacy_acp_models(
    result: &Value,
    default_levels: &[ReasoningEffort],
    catalog: &mut AcpDiscoveredCatalog,
) {
    let Some(avail) = result
        .pointer("/models/availableModels")
        .and_then(Value::as_array)
    else {
        return;
    };
    let mut seen = BTreeSet::new();
    for item in avail {
        let Some(id) = item
            .get("modelId")
            .or_else(|| item.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if !seen.insert(id.to_owned()) {
            continue;
        }
        let label = item
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(id)
            .to_owned();
        catalog.models.push(AcpDiscoveredModel {
            id: id.to_owned(),
            label,
            reasoning_levels: default_levels.to_vec(),
        });
    }
}

fn flatten_select_options(opt: &Value) -> Vec<&Value> {
    let Some(arr) = opt.get("options").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in arr {
        if let Some(nested) = entry.get("options").and_then(Value::as_array) {
            out.extend(nested.iter());
        } else {
            out.push(entry);
        }
    }
    out
}

pub(crate) fn parse_control_initialize_catalog(resp: &Value) -> AcpDiscoveredCatalog {
    let Some(items) = resp
        .pointer("/response/response/models")
        .and_then(Value::as_array)
    else {
        return AcpDiscoveredCatalog::default();
    };
    let has_primary = items
        .iter()
        .any(|m| m.get("overflow").and_then(Value::as_bool) != Some(true));
    let filtered: Vec<&Value> = items
        .iter()
        .filter(|m| !has_primary || m.get("overflow").and_then(Value::as_bool) != Some(true))
        .collect();
    let specific_resolved: BTreeSet<&str> = filtered
        .iter()
        .filter(|m| m.get("value").and_then(Value::as_str) != Some("default"))
        .filter_map(|m| m.get("resolvedModel").and_then(Value::as_str))
        .collect();
    let mut seen = BTreeSet::new();
    let mut models = Vec::new();
    for item in filtered {
        let value = item.get("value").and_then(Value::as_str).unwrap_or_default();
        let resolved = item
            .get("resolvedModel")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty());
        if value == "default" && resolved.is_some_and(|r| specific_resolved.contains(r)) {
            continue;
        }
        let id = resolved.unwrap_or(value).trim();
        if id.is_empty() || !seen.insert(id.to_owned()) {
            continue;
        }
        let label = resolve_control_model_label(item, id);
        let raw_levels: Vec<String> = item
            .get("supportedEffortLevels")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        models.push(AcpDiscoveredModel {
            id: id.to_owned(),
            label,
            reasoning_levels: parse_effort_list(&raw_levels),
        });
    }
    AcpDiscoveredCatalog {
        models,
        ..AcpDiscoveredCatalog::default()
    }
}

const MAX_VERSIONED_PREFIX_CHARS: usize = 48;

fn resolve_control_model_label(item: &Value, id: &str) -> String {
    let Some(display_name) = item
        .get("displayName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return id.to_owned();
    };
    if display_name.bytes().any(|b| b.is_ascii_digit()) {
        return display_name.to_owned();
    }
    let is_default = item
        .get("value")
        .and_then(Value::as_str)
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("default"));
    if let Some(prefix) = item
        .get("description")
        .and_then(Value::as_str)
        .and_then(description_leading_segment)
        && (is_default || prefix_matches_display_name(prefix, display_name))
    {
        return prefix.to_owned();
    }
    if !is_default
        && !display_name.chars().any(char::is_whitespace)
        && let Some(version) = extract_trailing_version(id)
    {
        return format!("{display_name} {version}");
    }
    display_name.to_owned()
}

fn description_leading_segment(description: &str) -> Option<&str> {
    let split_at = ["·", " - ", " — ", " – "]
        .iter()
        .filter_map(|sep| description.find(sep))
        .min()?;
    let prefix = description.get(..split_at)?.trim();
    if prefix.is_empty()
        || prefix.chars().count() > MAX_VERSIONED_PREFIX_CHARS
        || !prefix.bytes().any(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some(prefix)
}

fn prefix_matches_display_name(prefix: &str, display_name: &str) -> bool {
    let Some((head, tail)) = prefix.split_at_checked(display_name.len()) else {
        return false;
    };
    head.eq_ignore_ascii_case(display_name) && tail.starts_with(char::is_whitespace)
}

fn extract_trailing_version(id: &str) -> Option<String> {
    let mut parts: Vec<&str> = id.split('-').filter(|p| !p.is_empty()).collect();
    if parts.last().is_some_and(|p| is_date_stamp(p)) {
        parts.pop();
    }
    if parts.len() < 2 {
        return None;
    }
    if let Some(last) = parts.last().copied().filter(|p| is_dotted_version(p)) {
        let prefix = parts.get(..parts.len().saturating_sub(1)).unwrap_or(&[]);
        return prefix
            .iter()
            .any(|p| p.bytes().any(|b| b.is_ascii_alphabetic()))
            .then(|| last.to_owned());
    }
    let mut digits = Vec::new();
    while parts.len() > 1 && digits.len() < 3 {
        let Some(last) = parts.last().copied().filter(|p| is_version_number(p)) else {
            break;
        };
        parts.pop();
        digits.push(last);
    }
    if digits.is_empty()
        || !parts
            .iter()
            .any(|p| p.bytes().any(|b| b.is_ascii_alphabetic()))
    {
        return None;
    }
    digits.reverse();
    Some(digits.join("."))
}

fn is_date_stamp(part: &str) -> bool {
    part.len() == 8 && part.bytes().all(|b| b.is_ascii_digit())
}

fn is_version_number(part: &str) -> bool {
    (1..=2).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_digit())
}

fn is_dotted_version(part: &str) -> bool {
    let mut segments = part.split('.');
    let Some(first) = segments.next() else {
        return false;
    };
    let rest: Vec<&str> = segments.collect();
    !rest.is_empty()
        && rest.len() <= 2
        && is_version_number(first)
        && rest.iter().all(|seg| is_version_number(seg))
}

#[cfg(test)]
pub(crate) fn parse_jsonrpc_model_list_catalog(result: &Value) -> AcpDiscoveredCatalog {
    let mut seen = BTreeSet::new();
    let mut models = Vec::new();
    let _ = append_jsonrpc_model_list_page(result, &mut seen, &mut models);
    AcpDiscoveredCatalog {
        models,
        ..AcpDiscoveredCatalog::default()
    }
}

pub(crate) fn append_jsonrpc_model_list_page(
    result: &Value,
    seen: &mut BTreeSet<String>,
    models: &mut Vec<AcpDiscoveredModel>,
) -> Option<String> {
    if let Some(items) = result
        .get("data")
        .or_else(|| result.get("models"))
        .and_then(Value::as_array)
    {
        for item in items {
            if let Some(model) = parse_jsonrpc_model_item(item, seen) {
                models.push(model);
            }
        }
    }
    result
        .get("nextCursor")
        .or_else(|| result.get("next_cursor"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|cursor| !cursor.is_empty())
        .map(str::to_owned)
}

fn parse_jsonrpc_model_item(
    item: &Value,
    seen: &mut BTreeSet<String>,
) -> Option<AcpDiscoveredModel> {
    if item.get("hidden").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let id = item
        .get("model")
        .or_else(|| item.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    if !seen.insert(id.to_owned()) {
        return None;
    }
    let label = item
        .get("displayName")
        .or_else(|| item.get("name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(id)
        .to_owned();
    let raw_levels: Vec<String> = item
        .get("supportedReasoningEfforts")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|entry| {
                    entry
                        .get("reasoningEffort")
                        .and_then(Value::as_str)
                        .or_else(|| entry.as_str())
                        .map(str::to_owned)
                })
                .collect()
        })
        .unwrap_or_default();
    Some(AcpDiscoveredModel {
        id: id.to_owned(),
        label,
        reasoning_levels: parse_effort_list(&raw_levels),
    })
}

pub(crate) fn parse_effort_list(raw: &[String]) -> Vec<ReasoningEffort> {
    let mut out = Vec::new();
    for entry in raw {
        if let Some(level) = parse_effort(entry)
            && !out.contains(&level)
        {
            out.push(level);
        }
    }
    out
}

fn parse_effort(raw: &str) -> Option<ReasoningEffort> {
    let lower = raw.trim().to_ascii_lowercase();
    let norm = lower
        .strip_prefix("effort-")
        .or_else(|| lower.strip_prefix("thinking-"))
        .unwrap_or(&lower);
    match norm {
        "off" | "none" => Some(ReasoningEffort::Off),
        "low" => Some(ReasoningEffort::Low),
        "medium" => Some(ReasoningEffort::Medium),
        "high" => Some(ReasoningEffort::High),
        "xhigh" | "extra" | "max" | "ultra" => Some(ReasoningEffort::Extra),
        _ => None,
    }
}
