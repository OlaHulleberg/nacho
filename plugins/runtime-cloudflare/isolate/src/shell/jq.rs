use serde_json::Value;

pub fn cmd_jq(
    args: &[String],
    stdin: &str,
    files: impl Fn(&str) -> Option<String>,
) -> (String, String, i32) {
    let raw = args.iter().any(|a| a == "-r" || a == "--raw-output");
    let compact = args.iter().any(|a| a == "-c" || a == "--compact-output");
    let pos: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
    let filter = pos.first().map_or(".", |s| s.as_str());
    let input = match pos.get(1) {
        Some(path) => match files(path) {
            Some(body) => body,
            None => return (String::new(), format!("jq: {path}: No such file"), 2),
        },
        None => stdin.to_owned(),
    };
    let root: Value = match serde_json::from_str(input.trim()) {
        Ok(v) => v,
        Err(err) => return (String::new(), format!("jq: parse error: {err}"), 5),
    };
    let mut current = vec![root];
    for stage in filter.split('|').map(str::trim).filter(|s| !s.is_empty()) {
        let mut next = Vec::new();
        for item in current {
            match eval_stage(&item, stage) {
                Ok(values) => next.extend(values),
                Err(err) => return (String::new(), format!("jq: {err}"), 3),
            }
        }
        current = next;
    }
    let lines: Vec<String> = current
        .iter()
        .map(|v| format_value(v, raw, compact))
        .collect();
    (lines.join("\n"), String::new(), 0)
}

fn eval_stage(value: &Value, stage: &str) -> Result<Vec<Value>, String> {
    match stage {
        "." => Ok(vec![value.clone()]),
        "keys" => eval_keys(value),
        "length" => Ok(vec![Value::from(eval_length(value))]),
        "type" => Ok(vec![Value::String(json_type(value).to_owned())]),
        "values" => eval_values(value),
        ".[]" => eval_values(value),
        s if s.starts_with('.') => eval_path(value, s),
        other => Err(format!("unsupported filter: {other}")),
    }
}

fn eval_keys(value: &Value) -> Result<Vec<Value>, String> {
    match value {
        Value::Object(map) => {
            let keys = map.keys().map(|k| Value::String(k.clone())).collect();
            Ok(vec![Value::Array(keys)])
        }
        Value::Array(arr) => {
            let keys = (0..arr.len()).map(Value::from).collect();
            Ok(vec![Value::Array(keys)])
        }
        _ => Err("cannot get keys of primitive".to_owned()),
    }
}

fn eval_length(value: &Value) -> usize {
    match value {
        Value::String(s) => s.chars().count(),
        Value::Array(a) => a.len(),
        Value::Object(o) => o.len(),
        Value::Null => 0,
        _ => 1,
    }
}

fn eval_values(value: &Value) -> Result<Vec<Value>, String> {
    match value {
        Value::Array(arr) => Ok(arr.clone()),
        Value::Object(map) => Ok(map.values().cloned().collect()),
        _ => Err("cannot iterate over primitive".to_owned()),
    }
}

fn json_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn eval_path(root: &Value, expr: &str) -> Result<Vec<Value>, String> {
    let mut items = vec![root.clone()];
    for part in split_path_segments(expr) {
        let mut next = Vec::new();
        for item in items {
            apply_segment(&item, &part, &mut next);
        }
        items = next;
    }
    Ok(items)
}

fn split_path_segments(expr: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in expr.trim_start_matches('.').chars() {
        if ch == '.' {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else if ch == '[' {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            cur.push(ch);
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn apply_segment(item: &Value, part: &str, out: &mut Vec<Value>) {
    if part == "[]" {
        if let Ok(vals) = eval_values(item) {
            out.extend(vals);
        }
        return;
    }
    if let Some(inner) = part.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        if let Ok(idx) = inner.parse::<usize>() {
            out.push(item.get(idx).cloned().unwrap_or(Value::Null));
            return;
        }
        let key = inner.trim_matches('"').trim_matches('\'');
        out.push(item.get(key).cloned().unwrap_or(Value::Null));
        return;
    }
    let clean = part.trim_end_matches('?').trim_matches('"');
    out.push(item.get(clean).cloned().unwrap_or(Value::Null));
}

fn format_value(value: &Value, raw: bool, compact: bool) -> String {
    if raw && let Some(s) = value.as_str() {
        return s.to_owned();
    }
    if compact {
        serde_json::to_string(value).unwrap_or_else(|_| value.to_string())
    } else {
        serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
    }
}
