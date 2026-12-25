use nacho_contracts::services;
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json};
use crate::manifest::NAMESPACE;
use crate::store;
use crate::stream::SseContext;

const COUNTERS: [&str; 5] = [
    "input_tokens",
    "cached_input_tokens",
    "cache_write_tokens",
    "output_tokens",
    "reasoning_tokens",
];

pub async fn records<H: Host>(
    host: &H,
    ctx: &SseContext<'_>,
    frame: &Value,
) -> Result<Vec<Value>, HostError> {
    if frame["seq"].is_null() && frame["cost_scope"].is_null() && frame["token_scope"].is_null() {
        return Ok(vec![frame.clone()]);
    }
    let external = frame["external_session_id"]
        .as_str()
        .or(ctx.resumed)
        .unwrap_or_default();
    let key = format!(
        "usage:{}",
        json!([ctx.host_id, ctx.session_id, ctx.harness_id, external])
    );
    let resumed = ctx.resumed == Some(external);
    let mut conflict = None;
    loop {
        let previous = store::get::<Value, _>(host, NAMESPACE, &key)
            .await?
            .unwrap_or_default();
        if seen(&previous, ctx.turn_id, frame) {
            return Ok(Vec::new());
        }
        if conflict.as_ref() == Some(&previous) {
            return Err(HostError::new(
                "usage_storage",
                "Usage cursor did not advance",
            ));
        }
        let mut next = if frame["reset"] == true {
            json!({})
        } else {
            previous.clone()
        };
        if !next.is_object() {
            next = json!({});
        }
        let from_start = !resumed || frame["reset"] == true || previous["from_start"] == true;
        next["from_start"] = json!(from_start);
        let result = changes(&mut next, frame, !from_start);
        advance(&mut next, ctx.turn_id, frame);
        let write = json!({"namespace":NAMESPACE,"key":key,"expected":previous,"value":next});
        if call_json::<_, _, bool>(host, services::STORAGE, "kv_compare_put", &write).await? {
            return Ok(result);
        }
        conflict = Some(previous);
    }
}

fn seen(old: &Value, turn: u64, frame: &Value) -> bool {
    let last = old["turn"].as_u64().unwrap_or_default();
    if last != turn {
        return last > turn;
    }
    let id = frame["operation_id"].as_str().unwrap_or_default();
    frame["seq"].as_u64().is_some_and(|seq| {
        old["sequences"][id]
            .as_u64()
            .is_some_and(|last| last >= seq)
    })
}

fn advance(next: &mut Value, turn: u64, frame: &Value) {
    if next["turn"] != turn {
        next["sequences"] = json!({});
    }
    next["turn"] = json!(turn);
    if let Some(seq) = frame["seq"].as_u64() {
        let id = frame["operation_id"].as_str().unwrap_or_default();
        next["sequences"][id] = json!(seq);
    }
}

fn changes(state: &mut Value, frame: &Value, unknown_history: bool) -> Vec<Value> {
    let cost = cost_change(state, frame, unknown_history);
    let models_known = state["models"].is_object();
    let mut billed = model_changes(state, frame, unknown_history && !models_known);
    if !billed.is_empty() {
        reconcile_cost(&mut billed, cost);
        return billed;
    }
    if models_known
        && frame["model_totals"]
            .as_object()
            .is_some_and(|m| !m.is_empty())
        && cost.is_none_or(|c| c == 0.0)
    {
        return Vec::new();
    }
    let mut current = if frame["token_scope"] == "session" {
        let baseline = frame
            .get("token_baseline")
            .filter(|v| v.is_object())
            .unwrap_or(&state["tokens"]);
        let tokens = if baseline.is_null() && unknown_history {
            frame["last"].clone()
        } else {
            difference(frame, baseline)
        };
        state["tokens"] = difference(frame, &Value::Null);
        tokens
    } else {
        if frame["token_checkpoint"].is_object() {
            state["tokens"] = frame["token_checkpoint"].clone();
        }
        difference(frame, &Value::Null)
    };
    if !current.is_object() {
        current = json!({});
    }
    current["reported_cost_usd"] = json!(cost);
    current["model"] = frame["model"].clone();
    if nonzero(&current) {
        vec![current]
    } else {
        Vec::new()
    }
}

fn cost_change(state: &mut Value, frame: &Value, resumed: bool) -> Option<f64> {
    let current = frame["reported_cost_usd"].as_f64()?;
    if frame["cost_scope"] != "session" {
        return Some(current);
    }
    let old = frame["cost_baseline"]
        .as_f64()
        .or_else(|| state["cost"].as_f64());
    state["cost"] = json!(current);
    if old.is_none() && resumed {
        return None;
    }
    Some(subtract_cost(current, old))
}

fn subtract_cost(current: f64, old: Option<f64>) -> f64 {
    old.filter(|v| *v <= current)
        .map_or(current, |v| current - v)
}

fn difference(current: &Value, old: &Value) -> Value {
    let mut out = json!({});
    let read = |v: &Value, key: &str| v[key].as_u64().unwrap_or_default();
    let reset = COUNTERS.iter().any(|k| read(current, k) < read(old, k));
    for key in COUNTERS {
        let n = read(current, key);
        out[key] = json!(if reset {
            n
        } else {
            n.saturating_sub(read(old, key))
        });
    }
    if let Some(cost) = current["reported_cost_usd"].as_f64() {
        out["reported_cost_usd"] = json!(subtract_cost(cost, old["reported_cost_usd"].as_f64()));
    }
    out
}

fn nonzero(v: &Value) -> bool {
    COUNTERS
        .iter()
        .any(|key| v[*key].as_u64().is_some_and(|n| n > 0))
        || v["reported_cost_usd"].as_f64().is_some_and(|c| c > 0.0)
}

fn model_changes(state: &mut Value, frame: &Value, resumed: bool) -> Vec<Value> {
    let mut out = Vec::new();
    let Some(map) = frame["model_totals"].as_object() else {
        return out;
    };
    for (name, totals) in map {
        let mut record = difference(totals, &state["models"][name]);
        state["models"][name] = totals.clone();
        if !resumed && nonzero(&record) {
            record["model"] = json!(name);
            out.push(record);
        }
    }
    out
}

fn reconcile_cost(records: &mut Vec<Value>, cost: Option<f64>) {
    let Some(cost) = cost else {
        return;
    };
    if let [record] = records.as_mut_slice() {
        record["reported_cost_usd"] = json!(cost);
        return;
    }
    let total = records
        .iter()
        .filter_map(|r| r["reported_cost_usd"].as_f64())
        .sum::<f64>();
    if (total - cost).abs() < 1e-8 {
        return;
    }
    if total > cost {
        for record in records.iter_mut() {
            record["reported_cost_usd"] = json!(0);
        }
    } else {
        for record in records
            .iter_mut()
            .filter(|v| v["reported_cost_usd"].is_null())
        {
            record["reported_cost_usd"] = json!(0);
        }
    }
    let remaining = if total > cost { cost } else { cost - total };
    records.push(json!({"model":"Unattributed","reported_cost_usd":remaining}));
}
