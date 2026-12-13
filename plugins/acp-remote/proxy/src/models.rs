use std::collections::BTreeSet;
use std::process::Stdio;
use std::time::Duration;

use nacho_contracts::acp_remote::{
    AcpDiscoveredCatalog, AcpDiscoveredModel, AcpHarnessProfile, AcpModelDiscovery,
};
use nacho_contracts::llm::ReasoningEffort;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};

use crate::acp_stdio;
use crate::auth;

const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(60);

pub(crate) async fn discover_models(
    harness: &AcpHarnessProfile,
) -> Result<AcpDiscoveredCatalog, String> {
    match &harness.launch.model_discovery {
        AcpModelDiscovery::AcpSession => discover_acp_session(harness).await,
        AcpModelDiscovery::ControlInitialize { args } => {
            discover_control_initialize(harness, args).await
        }
        AcpModelDiscovery::JsonRpcModelList { args } => {
            discover_jsonrpc_model_list(harness, args).await
        }
    }
}

struct ProbeChild {
    _child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    stderr: Option<ChildStderr>,
}

fn spawn_probe(harness: &AcpHarnessProfile, args: &[String]) -> Result<ProbeChild, String> {
    let extra = &harness.launch.extra_path_dirs;
    let program = auth::resolve_binary_with(&harness.command, extra);
    let mut cmd = Command::new(&program);
    cmd.args(args)
        .env("PATH", auth::extended_path_with(extra))
        .env("NO_COLOR", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    auth::apply_saved_env(&mut cmd, &harness.id);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn `{}`: {e}", harness.command))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| "probe child stdin unavailable".to_owned())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "probe child stdout unavailable".to_owned())?;
    let stderr = child.stderr.take();
    Ok(ProbeChild {
        _child: child,
        stdin,
        lines: BufReader::new(stdout).lines(),
        stderr,
    })
}

async fn read_stderr_snippet(stderr: &mut Option<ChildStderr>) -> Option<String> {
    let mut pipe = stderr.take()?;
    let mut buf = Vec::new();
    let _ = tokio::time::timeout(Duration::from_millis(200), pipe.read_to_end(&mut buf)).await;
    let text = String::from_utf8_lossy(&buf);
    text.lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .map(|l| l.trim().chars().take(180).collect())
}

async fn write_line(stdin: &mut ChildStdin, payload: &Value) -> Result<(), String> {
    let line = format!("{payload}\n");
    stdin
        .write_all(line.as_bytes())
        .await
        .map_err(|e| format!("failed writing probe request: {e}"))?;
    stdin
        .flush()
        .await
        .map_err(|e| format!("failed flushing probe request: {e}"))
}

async fn wait_matching(
    proc: &mut ProbeChild,
    predicate: impl Fn(&Value) -> bool,
) -> Result<Value, String> {
    let future = async {
        loop {
            match proc.lines.next_line().await {
                Ok(Some(raw)) => {
                    if let Ok(val) = serde_json::from_str::<Value>(&raw)
                        && predicate(&val)
                    {
                        return Ok(val);
                    }
                }
                Ok(None) => {
                    let detail = read_stderr_snippet(&mut proc.stderr).await;
                    let msg = match detail {
                        Some(d) => format!("probe exited early: {d}"),
                        None => "probe process exited before responding".to_owned(),
                    };
                    return Err(msg);
                }
                Err(e) => return Err(format!("probe read error: {e}")),
            }
        }
    };
    match tokio::time::timeout(DISCOVERY_TIMEOUT, future).await {
        Ok(res) => res,
        Err(_) => {
            let detail = read_stderr_snippet(&mut proc.stderr).await;
            Err(match detail {
                Some(d) => format!("model discovery timed out: {d}"),
                None => "model discovery timed out".to_owned(),
            })
        }
    }
}

async fn discover_acp_session(
    harness: &AcpHarnessProfile,
) -> Result<AcpDiscoveredCatalog, String> {
    let mut args = harness.launch.base_args.clone();
    args.extend(harness.args.iter().cloned());
    let mut proc = spawn_probe(harness, &args)?;
    let init = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": acp_stdio::init_params(),
    });
    write_line(&mut proc.stdin, &init).await?;
    let _ = wait_matching(&mut proc, |v| v.get("id").and_then(Value::as_u64) == Some(1)).await?;
    let create = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "session/new",
        "params": { "cwd": "/tmp", "mcpServers": [] },
    });
    write_line(&mut proc.stdin, &create).await?;
    let resp = wait_matching(&mut proc, |v| v.get("id").and_then(Value::as_u64) == Some(2)).await?;
    if let Some(err) = resp.get("error") {
        return Err(format!("ACP session/new failed: {err}"));
    }
    let result = resp.get("result").cloned().unwrap_or(Value::Null);
    if let Some(sid) = result.get("sessionId").and_then(Value::as_str) {
        cleanup_probe_session(&mut proc, sid).await;
    }
    Ok(parse_acp_session_catalog(&result))
}

async fn cleanup_probe_session(proc: &mut ProbeChild, sid: &str) {
    let close = json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "session/close",
        "params": { "sessionId": sid },
    });
    let _ = write_line(&mut proc.stdin, &close).await;
    let del = json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "session/delete",
        "params": { "sessionId": sid },
    });
    if write_line(&mut proc.stdin, &del).await.is_ok() {
        let _ = tokio::time::timeout(
            Duration::from_millis(500),
            wait_matching(proc, |v| v.get("id").and_then(Value::as_u64) == Some(4)),
        )
        .await;
    }
}

async fn discover_control_initialize(
    harness: &AcpHarnessProfile,
    args: &[String],
) -> Result<AcpDiscoveredCatalog, String> {
    let mut proc = spawn_probe(harness, args)?;
    let req = json!({
        "type": "control_request",
        "request_id": "nacho-models",
        "request": { "subtype": "initialize" },
    });
    write_line(&mut proc.stdin, &req).await?;
    let resp = wait_matching(&mut proc, |v| {
        v.get("type").and_then(Value::as_str) == Some("control_response")
            && v.pointer("/response/request_id").and_then(Value::as_str) == Some("nacho-models")
    })
    .await?;
    Ok(parse_control_initialize_catalog(&resp))
}

const MODEL_LIST_PAGE_LIMIT: u64 = 100;
const MAX_MODEL_LIST_PAGES: usize = 10;

async fn discover_jsonrpc_model_list(
    harness: &AcpHarnessProfile,
    args: &[String],
) -> Result<AcpDiscoveredCatalog, String> {
    let mut proc = spawn_probe(harness, args)?;
    let init = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": { "clientInfo": { "name": "nacho-acp-proxy", "version": "0.1.0" } },
    });
    write_line(&mut proc.stdin, &init).await?;
    let _ = wait_matching(&mut proc, |v| v.get("id").and_then(Value::as_u64) == Some(1)).await?;
    let notif = json!({ "jsonrpc": "2.0", "method": "initialized" });
    write_line(&mut proc.stdin, &notif).await?;
    fetch_all_jsonrpc_model_pages(&mut proc).await
}

async fn fetch_all_jsonrpc_model_pages(
    proc: &mut ProbeChild,
) -> Result<AcpDiscoveredCatalog, String> {
    let mut seen_ids = BTreeSet::new();
    let mut seen_cursors = BTreeSet::new();
    let mut models = Vec::new();
    let mut cursor: Option<String> = None;
    let mut next_id: u64 = 2;
    for page in 0..MAX_MODEL_LIST_PAGES {
        let params = build_model_list_params(cursor.as_deref());
        let resp = send_model_list_request(proc, &mut next_id, params, page == 0).await?;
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
    proc: &mut ProbeChild,
    next_id: &mut u64,
    params: Value,
    allow_empty_fallback: bool,
) -> Result<Value, String> {
    let req_id = *next_id;
    *next_id += 1;
    let req = json!({ "jsonrpc": "2.0", "id": req_id, "method": "model/list", "params": params });
    write_line(&mut proc.stdin, &req).await?;
    let resp =
        wait_matching(proc, |v| v.get("id").and_then(Value::as_u64) == Some(req_id)).await?;
    let Some(err) = resp.get("error") else {
        return Ok(resp);
    };
    if !allow_empty_fallback {
        return Err(format!("model/list failed: {err}"));
    }
    let fallback_id = *next_id;
    *next_id += 1;
    let fallback =
        json!({ "jsonrpc": "2.0", "id": fallback_id, "method": "model/list", "params": {} });
    write_line(&mut proc.stdin, &fallback).await?;
    let fallback_resp = wait_matching(proc, |v| {
        v.get("id").and_then(Value::as_u64) == Some(fallback_id)
    })
    .await?;
    if let Some(fallback_err) = fallback_resp.get("error") {
        return Err(format!("model/list failed: {fallback_err}"));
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
