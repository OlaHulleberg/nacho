use std::collections::BTreeMap;

use nacho_contracts::acp_remote::{
    AcpAuthChallengeKind, AcpIntegrationConnection, AcpIntegrationFormChoice,
    AcpIntegrationFormField, AcpIntegrationInfo, AcpIntegrationMethod, AcpIntegrationMethodKind,
};
use serde_json::{Map, Value};

use crate::auth_parse::extract_device_code;

pub(crate) fn parse_integrations_json(
    body: &str,
    harness_id: &str,
) -> Result<Vec<AcpIntegrationInfo>, String> {
    let root: Value =
        serde_json::from_str(body).map_err(|err| format!("Invalid integrations JSON: {err}"))?;
    let items = root
        .get("data")
        .and_then(Value::as_array)
        .or_else(|| root.as_array())
        .ok_or_else(|| "Integrations response missing data array".to_owned())?;
    let mut parsed: Vec<AcpIntegrationInfo> = items
        .iter()
        .filter_map(parse_integration_item)
        .filter(|item| !item.methods.is_empty() || !item.connections.is_empty())
        .collect();
    let prefix = format!("{harness_id}-");
    parsed.sort_by_key(|item| integration_sort_tier(item, harness_id, &prefix));
    Ok(parsed)
}

fn integration_sort_tier(item: &AcpIntegrationInfo, harness_id: &str, prefix: &str) -> u8 {
    if !item.connections.is_empty() {
        return 0;
    }
    if item.id == harness_id || item.id.starts_with(prefix) {
        return 1;
    }
    if item
        .methods
        .iter()
        .any(|m| m.kind == AcpIntegrationMethodKind::OAuth)
    {
        return 2;
    }
    3
}

fn parse_integration_item(val: &Value) -> Option<AcpIntegrationInfo> {
    let id = val.get("id").and_then(Value::as_str)?.trim().to_owned();
    if id.is_empty() {
        return None;
    }
    let name = val
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&id)
        .to_owned();
    let methods = val
        .get("methods")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(parse_method).collect())
        .unwrap_or_default();
    let connections = val
        .get("connections")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(|c| parse_connection(c, &name)).collect())
        .unwrap_or_default();
    Some(AcpIntegrationInfo {
        id,
        name,
        methods,
        connections,
    })
}

fn parse_method(val: &Value) -> Option<AcpIntegrationMethod> {
    let kind_str = val.get("type").and_then(Value::as_str)?;
    let (kind, default_id, default_label) = match kind_str {
        "key" => (AcpIntegrationMethodKind::Key, "key", "API key"),
        "oauth" => (AcpIntegrationMethodKind::OAuth, "oauth", "Sign in"),
        _ => return None,
    };
    let id = val
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_id)
        .to_owned();
    let label = val
        .get("label")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_label)
        .to_owned();
    let form = val
        .get("form")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(parse_form_field).collect())
        .unwrap_or_default();
    Some(AcpIntegrationMethod {
        id,
        kind,
        label,
        form,
    })
}

fn parse_form_field(val: &Value) -> Option<AcpIntegrationFormField> {
    let key = val.get("key").and_then(Value::as_str)?.trim().to_owned();
    if key.is_empty() {
        return None;
    }
    let label = val
        .get("label")
        .or_else(|| val.get("message"))
        .or_else(|| val.get("title"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&key)
        .to_owned();
    let placeholder = val
        .get("placeholder")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let default_value = val.get("default").and_then(value_to_string);
    let choices = parse_form_choices(val);
    let hidden = val.get("hidden").and_then(Value::as_bool).unwrap_or(false);
    Some(AcpIntegrationFormField {
        key,
        label,
        placeholder,
        default_value,
        choices,
        hidden,
    })
}

fn parse_form_choices(val: &Value) -> Vec<AcpIntegrationFormChoice> {
    let Some(arr) = val
        .get("options")
        .or_else(|| val.get("choices"))
        .or_else(|| val.get("enum"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            if let Some(s) = item.as_str() {
                return Some(AcpIntegrationFormChoice {
                    value: s.to_owned(),
                    label: s.to_owned(),
                });
            }
            let value = item.get("value").and_then(value_to_string)?;
            let label = item
                .get("label")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&value)
                .to_owned();
            Some(AcpIntegrationFormChoice { value, label })
        })
        .collect()
}

fn parse_connection(val: &Value, fallback_name: &str) -> Option<AcpIntegrationConnection> {
    let kind = val.get("type").and_then(Value::as_str).unwrap_or("credential");
    if kind == "env" {
        let names: Vec<String> = val
            .get("names")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let joined = names.join(", ");
        let label = if joined.is_empty() {
            format!("{fallback_name} (env)")
        } else {
            format!("Env: {joined}")
        };
        return Some(AcpIntegrationConnection {
            id: format!("env:{joined}"),
            label,
            method: Some("env".to_owned()),
            removable: false,
        });
    }
    let id = val.get("id").and_then(Value::as_str)?.trim().to_owned();
    if id.is_empty() {
        return None;
    }
    let method = val
        .get("method")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let label = val
        .get("label")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_name)
        .to_owned();
    Some(AcpIntegrationConnection {
        id,
        label,
        method,
        removable: true,
    })
}

fn value_to_string(val: &Value) -> Option<String> {
    match val {
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

pub(crate) fn merge_form_answers(
    method: Option<&AcpIntegrationMethod>,
    provided: &BTreeMap<String, String>,
) -> Map<String, Value> {
    let mut merged = Map::new();
    if let Some(m) = method {
        for field in &m.form {
            if let Some(val) = provided.get(&field.key) {
                merged.insert(field.key.clone(), Value::String(val.clone()));
            } else if let Some(default_val) = &field.default_value {
                merged.insert(field.key.clone(), Value::String(default_val.clone()));
            } else if let Some(first) = field.choices.first() {
                merged.insert(field.key.clone(), Value::String(first.value.clone()));
            }
        }
    }
    for (k, v) in provided {
        merged
            .entry(k.clone())
            .or_insert_with(|| Value::String(v.clone()));
    }
    merged
}

pub(crate) fn extract_oauth_code(instructions: Option<&str>, url: Option<&str>) -> Option<String> {
    if let Some(text) = instructions
        && let Some(code) = extract_device_code(text)
    {
        return Some(code);
    }
    let query = url?.split_once('?')?.1;
    for pair in query.split('&') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        if matches!(k, "user_code" | "code") && !v.trim().is_empty() {
            return Some(v.trim().to_owned());
        }
    }
    None
}

pub(crate) fn classify_oauth_challenge(
    mode: Option<&str>,
    user_code: Option<&str>,
) -> AcpAuthChallengeKind {
    if mode == Some("code") {
        AcpAuthChallengeKind::PasteCodeBack
    } else if user_code.is_some() {
        AcpAuthChallengeKind::EnterCodeOnSite
    } else {
        AcpAuthChallengeKind::AwaitApproval
    }
}

pub(crate) fn summarize_connections(integrations: &[AcpIntegrationInfo]) -> Option<String> {
    let names: Vec<&str> = integrations
        .iter()
        .filter(|i| !i.connections.is_empty())
        .map(|i| i.name.as_str())
        .collect();
    match names.len() {
        0 => None,
        1 => Some(names[0].to_owned()),
        2 => Some(format!("{}, {}", names[0], names[1])),
        n => Some(format!("{n} providers")),
    }
}

pub(crate) fn is_safe_segment(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 160
        && !matches!(value, "." | "..")
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub(crate) fn render_path(template: &str, vars: &[(&str, &str)]) -> String {
    let mut out = template.to_owned();
    for (k, v) in vars {
        out = out.replace(&format!("{{{k}}}"), v);
    }
    out
}

pub(crate) fn extract_api_error(body: &str, status: u16) -> String {
    if let Ok(val) = serde_json::from_str::<Value>(body) {
        for ptr in ["/error", "/message", "/data/error", "/data/message"] {
            if let Some(msg) = val.pointer(ptr).and_then(Value::as_str)
                && !msg.trim().is_empty()
            {
                return msg.trim().to_owned();
            }
        }
        if let Some(errors) = val.get("errors").and_then(Value::as_array)
            && let Some(first) = errors.first().and_then(|e| e.get("message")).and_then(Value::as_str)
        {
            return first.trim().to_owned();
        }
    }
    let snippet: String = body.trim().chars().take(180).collect();
    if snippet.is_empty() {
        format!("Integration API returned HTTP {status}")
    } else {
        format!("Integration API returned HTTP {status}: {snippet}")
    }
}
