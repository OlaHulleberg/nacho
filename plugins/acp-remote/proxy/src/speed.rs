use std::collections::BTreeSet;

use nacho_contracts::providers::ServiceTier;
use serde_json::Value;

use crate::turn::{self, Events};

fn with_standard(mut tiers: Vec<ServiceTier>) -> Vec<ServiceTier> {
    if !tiers.is_empty() {
        let is_default = !tiers.iter().any(|tier| tier.is_default);
        tiers.insert(
            0,
            ServiceTier {
                id: "default".into(),
                label: "Standard".into(),
                description: "Standard speed and usage".into(),
                is_default,
            },
        );
    }
    tiers
}

pub fn control_tiers(item: &Value, init: &Value) -> Vec<ServiceTier> {
    if item["supportsFastMode"] != true {
        return Vec::new();
    }
    with_standard(vec![ServiceTier {
        id: "fast".into(),
        label: "Fast".into(),
        description: "Faster replies may cost more".into(),
        is_default: init["fast_mode_state"] == "on",
    }])
}

pub fn rpc_tiers(item: &Value) -> Vec<ServiceTier> {
    let entries = item["serviceTiers"]
        .as_array()
        .filter(|tiers| !tiers.is_empty());
    let mut seen = BTreeSet::new();
    let mut tiers = Vec::new();
    for entry in entries
        .or_else(|| item["additionalSpeedTiers"].as_array())
        .into_iter()
        .flatten()
    {
        let Some(id) = entry["id"]
            .as_str()
            .or_else(|| entry.as_str())
            .map(str::trim)
        else {
            continue;
        };
        if matches!(id, "" | "default") || !seen.insert(id) {
            continue;
        }
        let label = entry["name"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(match id {
                "priority" | "fast" => "Fast",
                _ => id,
            });
        tiers.push(ServiceTier {
            id: id.into(),
            label: label.into(),
            description: entry["description"].as_str().unwrap_or_default().into(),
            is_default: item["defaultServiceTier"] == id,
        });
    }
    with_standard(tiers)
}

pub fn control_args(tier: Option<&str>, args: &mut Vec<String>) {
    let settings = match tier {
        Some("fast") => r#"{"fastMode":true}"#,
        Some("default") => r#"{"fastMode":false}"#,
        _ => return,
    };
    args.extend(["--settings".to_owned(), settings.to_owned()]);
}

pub fn report_control_fallback(tx: &Events, frame: &Value) {
    if frame["type"] != "result" || !frame["parent_tool_use_id"].is_null() {
        return;
    }
    let message = match frame["fast_mode_state"].as_str() {
        Some("cooldown") => "Fast mode is cooling down. The harness reported standard speed.",
        Some("off") => match frame["fast_mode_disabled_reason"].as_str() {
            Some("preference") => "Fast mode is disabled by your organization.",
            Some("extra_usage_disabled") => "Fast mode requires usage credits.",
            Some("model_not_allowed") => "Fast mode is unavailable for this model.",
            _ => "Fast mode was requested, but the harness reported it was off.",
        },
        _ => return,
    };
    turn::notice(tx, "warning", message);
}
