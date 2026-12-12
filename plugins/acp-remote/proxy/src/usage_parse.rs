use std::collections::BTreeSet;

use nacho_contracts::acp_remote::AcpProxyUsageLimitsRes;
use nacho_contracts::usage::{UsageLimitWindow, UsageWindowKind};
use serde_json::Value;

const SESSION_DEFAULT_MINS: u32 = 300;
const WEEKLY_MINS: u32 = 10_080;
const MONTHLY_MINS: u32 = 43_200;
const EPOCH_MS_THRESHOLD: u64 = 1_000_000_000_000;

pub(crate) fn window_kind_for_mins(mins: u32) -> UsageWindowKind {
    if mins >= MONTHLY_MINS {
        UsageWindowKind::Monthly
    } else if mins >= WEEKLY_MINS {
        UsageWindowKind::Weekly
    } else {
        UsageWindowKind::Session
    }
}

pub(crate) fn default_label_for_kind(kind: UsageWindowKind) -> &'static str {
    match kind {
        UsageWindowKind::Session => "Session",
        UsageWindowKind::Weekly => "Weekly",
        UsageWindowKind::Monthly => "Monthly",
        UsageWindowKind::Other => "Usage",
    }
}

pub(crate) fn normalize_epoch_ms(raw: u64) -> Option<u64> {
    if raw == 0 {
        None
    } else if raw >= EPOCH_MS_THRESHOLD {
        Some(raw)
    } else {
        raw.checked_mul(1_000)
    }
}

pub(crate) fn parse_timestamp_ms(val: &Value) -> Option<u64> {
    if let Some(num) = val.as_u64() {
        return normalize_epoch_ms(num);
    }
    if let Some(num) = val.as_f64()
        && num.is_finite()
        && num > 0.0
    {
        return normalize_epoch_ms(num.round() as u64);
    }
    val.as_str().and_then(parse_iso8601_ms)
}

pub(crate) fn parse_iso8601_ms(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    let (date_part, rest) = trimmed.split_once('T').or_else(|| trimmed.split_once('t'))?;
    let (year, month, day) = parse_iso_date(date_part)?;
    let (time_part, offset_secs) = split_timezone(rest)?;
    let (hour, minute, second, millis) = parse_iso_time(time_part)?;
    let days = days_from_civil(year, month, day)?;
    let total_secs = days
        .checked_mul(86_400)?
        .checked_add(i64::from(hour) * 3_600)?
        .checked_add(i64::from(minute) * 60)?
        .checked_add(i64::from(second))?
        .checked_sub(offset_secs)?;
    if total_secs < 0 {
        return None;
    }
    u64::try_from(total_secs)
        .ok()?
        .checked_mul(1_000)?
        .checked_add(u64::from(millis))
}

fn parse_iso_date(date: &str) -> Option<(i64, u32, u32)> {
    let mut parts = date.split('-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: u32 = parts.next()?.parse().ok()?;
    let day: u32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    Some((year, month, day))
}

fn split_timezone(rest: &str) -> Option<(&str, i64)> {
    if let Some(time) = rest.strip_suffix('Z').or_else(|| rest.strip_suffix('z')) {
        return Some((time, 0));
    }
    let idx = rest.rfind(['+', '-'])?;
    let (time, tz) = rest.split_at(idx);
    let sign = if tz.starts_with('-') { -1_i64 } else { 1_i64 };
    let digits = &tz[1..];
    let (h_str, m_str) = match digits.split_once(':') {
        Some((h, m)) => (h, m),
        None if digits.len() == 4 => digits.split_at(2),
        None if digits.len() == 2 => (digits, "0"),
        _ => return None,
    };
    let hours: i64 = h_str.parse().ok()?;
    let mins: i64 = m_str.parse().ok()?;
    Some((time, sign * (hours * 3_600 + mins * 60)))
}

fn parse_iso_time(time: &str) -> Option<(u32, u32, u32, u32)> {
    let (hms, frac) = match time.split_once('.') {
        Some((l, r)) => (l, Some(r)),
        None => (time, None),
    };
    let mut parts = hms.split(':');
    let hour: u32 = parts.next()?.parse().ok()?;
    let minute: u32 = parts.next()?.parse().ok()?;
    let second: u32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let millis = frac.map_or(0, parse_millis_fraction);
    Some((hour, minute, second.min(59), millis))
}

fn parse_millis_fraction(frac: &str) -> u32 {
    let digits: String = frac.chars().take_while(char::is_ascii_digit).take(3).collect();
    if digits.is_empty() {
        return 0;
    }
    let val: u32 = digits.parse().unwrap_or(0);
    match digits.len() {
        1 => val * 100,
        2 => val * 10,
        _ => val,
    }
}

fn days_from_civil(year: i64, month: u32, day: u32) -> Option<i64> {
    let m = i64::from(month);
    let d = i64::from(day);
    let y = year - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era.checked_mul(146_097)?.checked_add(doe)?.checked_sub(719_468)
}

pub(crate) fn parse_jsonrpc_rate_limits(result: &Value) -> AcpProxyUsageLimitsRes {
    let mut windows = Vec::new();
    let mut seen_limits = BTreeSet::new();
    let mut plan = None;
    if let Some(rl) = result.get("rateLimits").filter(|v| v.is_object()) {
        if let Some(id) = rl.get("limitId").and_then(Value::as_str) {
            seen_limits.insert(id.to_owned());
        }
        plan = extract_non_empty_str(rl.get("planType"));
        collect_jsonrpc_bucket(rl, &mut windows);
    }
    if let Some(by_id) = result.get("rateLimitsByLimitId").and_then(Value::as_object) {
        for (key, rl) in by_id {
            let limit_id = rl.get("limitId").and_then(Value::as_str).unwrap_or(key);
            if !seen_limits.insert(limit_id.to_owned()) {
                continue;
            }
            if plan.is_none() {
                plan = extract_non_empty_str(rl.get("planType"));
            }
            collect_jsonrpc_bucket(rl, &mut windows);
        }
    }
    AcpProxyUsageLimitsRes {
        banked_resets: result
            .pointer("/rateLimitResetCredits/availableCount")
            .and_then(Value::as_u64)
            .and_then(|count| u32::try_from(count).ok()),
        plan,
        windows,
        detail: None,
    }
}

pub(crate) fn parse_jsonrpc_rate_limits_windows(params: &Value) -> Vec<UsageLimitWindow> {
    if params.get("rateLimits").is_some() || params.get("rateLimitsByLimitId").is_some() {
        return parse_jsonrpc_rate_limits(params).windows;
    }
    let mut windows = Vec::new();
    collect_jsonrpc_bucket(params, &mut windows);
    windows
}

fn collect_jsonrpc_bucket(bucket: &Value, out: &mut Vec<UsageLimitWindow>) {
    let limit_id = extract_non_empty_str(bucket.get("limitId")).unwrap_or_default();
    let limit_name = extract_non_empty_str(bucket.get("limitName"));
    let specs: [(&str, u32); 3] = [
        ("primary", SESSION_DEFAULT_MINS),
        ("secondary", WEEKLY_MINS),
        ("individualLimit", WEEKLY_MINS),
    ];
    for (slot, fallback_mins) in specs {
        let Some(entry) = bucket.get(slot).filter(|v| v.is_object()) else {
            continue;
        };
        let Some(used) = entry.get("usedPercent").and_then(Value::as_f64) else {
            continue;
        };
        let dur = entry
            .get("windowDurationMins")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .filter(|v| *v > 0)
            .unwrap_or(fallback_mins);
        let kind = window_kind_for_mins(dur);
        let base_label = default_label_for_kind(kind);
        let label = match limit_name.as_deref() {
            Some(prefix) => format!("{prefix} · {base_label}"),
            None => base_label.to_owned(),
        };
        let id = if limit_id.is_empty() {
            slot.to_owned()
        } else {
            format!("{limit_id}:{slot}")
        };
        let resets_at_ms = entry.get("resetsAt").and_then(parse_timestamp_ms);
        out.push(UsageLimitWindow {
            id,
            kind,
            label,
            used_percent: used.clamp(0.0, 100.0),
            window_duration_mins: Some(dur),
            resets_at_ms,
        });
    }
}

pub(crate) fn parse_control_get_usage(resp: &Value) -> AcpProxyUsageLimitsRes {
    let inner = resp.pointer("/response/response").unwrap_or(resp);
    let plan = extract_non_empty_str(inner.get("subscription_type"));
    let Some(limits) = inner.get("rate_limits").filter(|v| v.is_object()) else {
        return AcpProxyUsageLimitsRes {
            banked_resets: None,
            plan,
            windows: Vec::new(),
            detail: Some("Rate limits unavailable".to_owned()),
        };
    };
    let mut windows = Vec::new();
    if let Some(w) = parse_control_window(limits.get("five_hour"), "five_hour", UsageWindowKind::Session, "Session", SESSION_DEFAULT_MINS) {
        windows.push(w);
    }
    if let Some(w) = parse_control_window(limits.get("seven_day"), "seven_day", UsageWindowKind::Weekly, "Weekly", WEEKLY_MINS) {
        windows.push(w);
    }
    collect_control_model_scoped(limits, &mut windows);
    AcpProxyUsageLimitsRes {
        banked_resets: None,
        plan,
        windows,
        detail: None,
    }
}

fn parse_control_window(
    entry: Option<&Value>,
    id: &str,
    kind: UsageWindowKind,
    label: &str,
    dur: u32,
) -> Option<UsageLimitWindow> {
    let obj = entry.filter(|v| v.is_object())?;
    let used = obj
        .get("utilization_precise")
        .or_else(|| obj.get("utilization"))
        .and_then(Value::as_f64)?;
    let resets_at_ms = obj.get("resets_at").and_then(parse_timestamp_ms);
    Some(UsageLimitWindow {
        id: id.to_owned(),
        kind,
        label: label.to_owned(),
        used_percent: used.clamp(0.0, 100.0),
        window_duration_mins: Some(dur),
        resets_at_ms,
    })
}

fn collect_control_model_scoped(limits: &Value, out: &mut Vec<UsageLimitWindow>) {
    let Some(scoped) = limits.get("model_scoped").and_then(Value::as_array) else {
        return;
    };
    for (idx, item) in scoped.iter().enumerate() {
        let Some(used) = item
            .get("utilization_precise")
            .or_else(|| item.get("utilization"))
            .and_then(Value::as_f64)
        else {
            continue;
        };
        let display = extract_non_empty_str(item.get("display_name"))
            .unwrap_or_else(|| format!("Model {}", idx + 1));
        let resets_at_ms = item.get("resets_at").and_then(parse_timestamp_ms);
        out.push(UsageLimitWindow {
            id: format!("model_scoped:{display}"),
            kind: UsageWindowKind::Weekly,
            label: format!("Weekly · {display}"),
            used_percent: used.clamp(0.0, 100.0),
            window_duration_mins: Some(WEEKLY_MINS),
            resets_at_ms,
        });
    }
}

pub(crate) fn parse_cli_rate_limit_event(val: &Value) -> Vec<UsageLimitWindow> {
    let info = val.get("rate_limit_info").unwrap_or(val);
    let Some(raw_util) = info.get("utilization").and_then(Value::as_f64) else {
        return Vec::new();
    };
    let used = if raw_util <= 1.0 {
        raw_util * 100.0
    } else {
        raw_util
    };
    let rate_type = info
        .get("rateLimitType")
        .or_else(|| info.get("rate_limit_type"))
        .and_then(Value::as_str)
        .unwrap_or("five_hour");
    let (kind, label, dur) = match rate_type {
        "seven_day" | "weekly" => (UsageWindowKind::Weekly, "Weekly", WEEKLY_MINS),
        "monthly" => (UsageWindowKind::Monthly, "Monthly", MONTHLY_MINS),
        _ => (UsageWindowKind::Session, "Session", SESSION_DEFAULT_MINS),
    };
    let resets_at_ms = info
        .get("resetsAt")
        .or_else(|| info.get("resets_at"))
        .and_then(parse_timestamp_ms);
    vec![UsageLimitWindow {
        id: rate_type.to_owned(),
        kind,
        label: label.to_owned(),
        used_percent: used.clamp(0.0, 100.0),
        window_duration_mins: Some(dur),
        resets_at_ms,
    }]
}

pub(crate) fn parse_integration_usage_limits(body: &str) -> Result<AcpProxyUsageLimitsRes, String> {
    let parsed: Value =
        serde_json::from_str(body).map_err(|e| format!("invalid usage limits JSON: {e}"))?;
    let data = match parsed.get("data") {
        Some(Value::Null) => {
            return Ok(AcpProxyUsageLimitsRes {
                banked_resets: None,
                plan: None,
                windows: Vec::new(),
                detail: Some("No active usage limits reported".to_owned()),
            });
        }
        Some(inner) => inner,
        None => &parsed,
    };
    let mut windows = Vec::new();
    if let Some(go) = data.get("go").filter(|v| v.is_object()) {
        collect_go_windows(go, &mut windows);
    }
    if let Some(budgets) = data.get("budgets").and_then(Value::as_array) {
        collect_budget_windows(budgets, &mut windows);
    }
    let detail = windows
        .is_empty()
        .then(|| "No active usage limits reported".to_owned());
    Ok(AcpProxyUsageLimitsRes {
        banked_resets: None,
        plan: extract_non_empty_str(data.get("plan")),
        windows,
        detail,
    })
}

fn collect_go_windows(go: &Value, out: &mut Vec<UsageLimitWindow>) {
    let specs: [(&str, UsageWindowKind, &str, u32); 3] = [
        ("rolling", UsageWindowKind::Session, "Go · Session", SESSION_DEFAULT_MINS),
        ("weekly", UsageWindowKind::Weekly, "Go · Weekly", WEEKLY_MINS),
        ("monthly", UsageWindowKind::Monthly, "Go · Monthly", MONTHLY_MINS),
    ];
    for (key, kind, label, dur) in specs {
        let Some(entry) = go.get(key).filter(|v| v.is_object()) else {
            continue;
        };
        let Some(used) = extract_percent(entry) else {
            continue;
        };
        let resets_at_ms = entry
            .get("resetsAt")
            .or_else(|| entry.get("resetAt"))
            .or_else(|| entry.get("resets_at"))
            .and_then(parse_timestamp_ms);
        out.push(UsageLimitWindow {
            id: format!("go:{key}"),
            kind,
            label: label.to_owned(),
            used_percent: used.clamp(0.0, 100.0),
            window_duration_mins: Some(dur),
            resets_at_ms,
        });
    }
}

fn collect_budget_windows(budgets: &[Value], out: &mut Vec<UsageLimitWindow>) {
    for (idx, item) in budgets.iter().enumerate() {
        let spent = item.get("spent").and_then(Value::as_f64);
        let limit = item.get("limit").and_then(Value::as_f64);
        let used = match (spent, limit) {
            (Some(s), Some(l)) if l > 0.0 => (s / l) * 100.0,
            _ => match extract_percent(item) {
                Some(p) => p,
                None => continue,
            },
        };
        let name = extract_non_empty_str(item.get("label"))
            .or_else(|| extract_non_empty_str(item.get("name")))
            .or_else(|| extract_non_empty_str(item.get("provider")))
            .unwrap_or_else(|| format!("Budget {}", idx + 1));
        let resets_at_ms = item
            .get("resetsAt")
            .or_else(|| item.get("resetAt"))
            .or_else(|| item.get("resets_at"))
            .and_then(parse_timestamp_ms);
        out.push(UsageLimitWindow {
            id: format!("budget:{idx}:{name}"),
            kind: UsageWindowKind::Monthly,
            label: name,
            used_percent: used.clamp(0.0, 100.0),
            window_duration_mins: Some(MONTHLY_MINS),
            resets_at_ms,
        });
    }
}

fn extract_percent(obj: &Value) -> Option<f64> {
    if let Some(p) = obj
        .get("usagePercent")
        .or_else(|| obj.get("usedPercent"))
        .or_else(|| obj.get("usagePercentage"))
        .or_else(|| obj.get("usage_percentage"))
        .or_else(|| obj.get("percent"))
        .or_else(|| obj.get("utilization"))
        .and_then(Value::as_f64)
    {
        return Some(p);
    }
    let used = obj.get("used").or_else(|| obj.get("spent")).and_then(Value::as_f64)?;
    let limit = obj.get("limit").and_then(Value::as_f64)?;
    (limit > 0.0).then_some((used / limit) * 100.0)
}

pub(crate) fn parse_acp_ext_account_read(result: &Value) -> AcpProxyUsageLimitsRes {
    let plan = extract_non_empty_str(result.pointer("/plan/title"))
        .or_else(|| extract_non_empty_str(result.pointer("/plan/name")));
    let mut windows = Vec::new();
    if let Some(budget) = result.get("budget").filter(|v| v.is_object())
        && let Some(used) = budget
            .get("usagePercentage")
            .or_else(|| budget.get("usage_percentage"))
            .and_then(Value::as_f64)
    {
        let resets_at_ms = budget
            .get("resetAt")
            .or_else(|| budget.get("reset_at"))
            .and_then(parse_timestamp_ms);
        windows.push(UsageLimitWindow {
            id: "monthly".to_owned(),
            kind: UsageWindowKind::Monthly,
            label: "Monthly".to_owned(),
            used_percent: used.clamp(0.0, 100.0),
            window_duration_mins: Some(MONTHLY_MINS),
            resets_at_ms,
        });
    }
    let detail = if windows.is_empty() {
        extract_non_empty_str(result.get("status"))
            .map(|s| format!("Account status: {s}"))
            .or_else(|| Some("No active usage budget reported".to_owned()))
    } else {
        None
    };
    AcpProxyUsageLimitsRes {
        banked_resets: None,
        plan,
        windows,
        detail,
    }
}

fn extract_non_empty_str(val: Option<&Value>) -> Option<String> {
    val.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_iso8601_utc_and_offset_with_fraction() {
        let z = parse_iso8601_ms("2027-01-01T00:00:00Z").expect("z timestamp");
        assert_eq!(z, 1_798_761_600_000);
        let frac = parse_iso8601_ms("2026-12-15T18:00:00.504421+00:00").expect("frac timestamp");
        assert_eq!(frac % 1_000, 504);
        let plus_two = parse_iso8601_ms("2027-01-01T02:00:00+02:00").expect("offset timestamp");
        assert_eq!(plus_two, z);
    }

    #[test]
    fn parses_jsonrpc_rate_limits_and_deduplicates_by_limit_id() {
        let payload = json!({
            "rateLimits": {
                "limitId": "default",
                "primary": { "usedPercent": 7, "windowDurationMins": 10080, "resetsAt": 1797493621 },
                "secondary": { "usedPercent": 22.5, "windowDurationMins": 300, "resetsAt": 1797400000 },
                "planType": "pro"
            },
            "rateLimitsByLimitId": {
                "default": {
                    "limitId": "default",
                    "primary": { "usedPercent": 7, "windowDurationMins": 10080, "resetsAt": 1797493621 },
                    "planType": "pro"
                },
                "extra": {
                    "limitId": "extra",
                    "limitName": "Fast",
                    "primary": { "usedPercent": 40, "windowDurationMins": 300, "resetsAt": 1797400500 }
                }
            }
        });
        let parsed = parse_jsonrpc_rate_limits(&payload);
        assert_eq!(parsed.plan.as_deref(), Some("pro"));
        assert_eq!(parsed.windows.len(), 3);
        assert_eq!(parsed.windows[0].kind, UsageWindowKind::Weekly);
        assert_eq!(parsed.windows[0].resets_at_ms, Some(1_797_493_621_000));
        assert_eq!(parsed.windows[1].kind, UsageWindowKind::Session);
        assert_eq!(parsed.windows[2].label, "Fast · Session");
    }

    #[test]
    fn reads_account_reset_balance_independently_of_credit_details() {
        for count in [0, 1, 3] {
            let result = json!({
                "rateLimitResetCredits": { "availableCount": count, "credits": null }
            });
            assert_eq!(parse_jsonrpc_rate_limits(&result).banked_resets, Some(count));
        }
        for balance in [json!(null), json!({}), json!({"availableCount": -1})] {
            let result = json!({ "rateLimitResetCredits": balance });
            assert_eq!(parse_jsonrpc_rate_limits(&result).banked_resets, None);
        }
    }

    #[test]
    fn parses_control_get_usage_with_model_scoped() {
        let resp = json!({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": "nacho-usage",
                "response": {
                    "subscription_type": "max",
                    "rate_limits": {
                        "five_hour": { "utilization": 12, "resets_at": "2026-12-12T06:00:00Z" },
                        "seven_day": { "utilization": 23, "utilization_precise": 22.5, "resets_at": "2026-12-15T18:00:00.504421+00:00" },
                        "model_scoped": [
                            { "display_name": "Fable", "utilization": 25, "utilization_precise": 24.7, "resets_at": "2026-12-15T18:00:00.504625+00:00" }
                        ]
                    }
                }
            }
        });
        let parsed = parse_control_get_usage(&resp);
        assert_eq!(parsed.plan.as_deref(), Some("max"));
        assert_eq!(parsed.windows.len(), 3);
        assert_eq!(parsed.windows[0].kind, UsageWindowKind::Session);
        assert!((parsed.windows[1].used_percent - 22.5).abs() < 0.001);
        assert_eq!(parsed.windows[2].label, "Weekly · Fable");
    }

    #[test]
    fn parses_integration_usage_limits_null_and_populated() {
        let empty = parse_integration_usage_limits(r#"{"data":null}"#).expect("null data");
        assert!(empty.windows.is_empty());
        assert!(empty.detail.is_some());

        let populated = parse_integration_usage_limits(
            r#"{"data":{"go":{"rolling":{"usagePercent":18.5,"resetsAt":1797400000000},"weekly":{"usagePercent":42,"resetsAt":1797500000000},"monthly":{"usagePercent":11,"resetsAt":1798000000000}},"budgets":[{"name":"Team","spent":25,"limit":100}]}}"#,
        )
        .expect("populated");
        assert_eq!(populated.windows.len(), 4);
        assert_eq!(populated.windows[0].label, "Go · Session");
        assert_eq!(populated.windows[1].label, "Go · Weekly");
        assert_eq!(populated.windows[2].label, "Go · Monthly");
        assert_eq!(populated.windows[3].label, "Team");
        assert!((populated.windows[3].used_percent - 25.0).abs() < 0.001);
    }

    #[test]
    fn parses_acp_ext_account_read_camel_and_snake_case() {
        let camel = json!({
            "status": "ready",
            "plan": { "name": "INDIVIDUAL", "title": "Pro" },
            "budget": { "usagePercentage": 2.55, "resetAt": "2027-01-01T00:00:00Z" }
        });
        let parsed = parse_acp_ext_account_read(&camel);
        assert_eq!(parsed.plan.as_deref(), Some("Pro"));
        assert_eq!(parsed.windows.len(), 1);
        assert_eq!(parsed.windows[0].kind, UsageWindowKind::Monthly);
        assert!((parsed.windows[0].used_percent - 2.55).abs() < 0.001);
        assert_eq!(parsed.windows[0].resets_at_ms, Some(1_798_761_600_000));
    }
}
