#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::collections::BTreeMap;
use std::sync::Mutex;

use nacho_contracts::model_catalog::ModelPricing;
use nacho_contracts::services;
use nacho_contracts::storage::{KvGetReq, KvPutReq};
use nacho_contracts::topics;
use nacho_contracts::ui::{UiActionReq, UiNode, UiSurface};
use nacho_contracts::usage::{
    UsageLimitSnapshot, UsageLimitWindow, UsageLimitsRes, UsageRecord, UsageWindowKind,
};
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture, block_on, decode, encode};
use crate::manifest::UI_SHELL_SERVICE;
use crate::math::{PaceStatus, aggregate_records, compute_window_metrics, format_reset_countdown};
use crate::store::UsagePeriod;

#[derive(Default)]
struct FakeHost {
    kv: Mutex<BTreeMap<(String, String), Value>>,
    shell_calls: Mutex<Vec<String>>,
    emitted: Mutex<Vec<String>>,
    limits_res: Mutex<Option<UsageLimitsRes>>,
    pricing: Mutex<Option<ModelPricing>>,
}

impl FakeHost {
    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match (service, method) {
            (services::STORAGE, "kv_get") => {
                let req: KvGetReq = decode(input)?;
                let val = self
                    .kv
                    .lock()
                    .unwrap()
                    .get(&(req.namespace, req.key))
                    .cloned();
                Ok(json!({ "value": val }))
            }
            (services::STORAGE, "kv_put") => {
                let req: KvPutReq = decode(input)?;
                self.kv
                    .lock()
                    .unwrap()
                    .insert((req.namespace, req.key), req.value);
                Ok(Value::Null)
            }
            (UI_SHELL_SERVICE, _) => {
                self.shell_calls.lock().unwrap().push(method.to_owned());
                Ok(Value::Null)
            }
            (services::ACP_REMOTE, "read_usage_limits") => {
                let res = self.limits_res.lock().unwrap().clone();
                match res {
                    Some(r) => encode(&r),
                    None => Err(HostError::new("unavailable", "acp_remote disabled")),
                }
            }
            (services::MODEL_CATALOG, "lookup") => {
                let p = self.pricing.lock().unwrap().clone();
                Ok(json!({
                    "capabilities": p.map(|pricing| json!({ "pricing": pricing }))
                }))
            }
            _ => Err(HostError::new("unavailable", "service unavailable")),
        }
    }
}

impl Host for FakeHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        let out = self.handle(service, method, input);
        Box::pin(async move { out })
    }

    fn emit<'a>(&'a self, topic: &'a str, _data: Value) -> HostFuture<'a, Result<(), HostError>> {
        self.emitted.lock().unwrap().push(topic.to_owned());
        Box::pin(async { Ok(()) })
    }
}

fn find_progress_nodes<'a>(node: &'a UiNode, out: &mut Vec<&'a UiNode>) {
    match node {
        UiNode::Progress { .. } => out.push(node),
        UiNode::Box { children, .. }
        | UiNode::Clickable { children, .. }
        | UiNode::Scroll { children, .. }
        | UiNode::Overlay { children, .. }
        | UiNode::Column { children, .. }
        | UiNode::Row { children, .. }
        | UiNode::Grid { children, .. }
        | UiNode::Card { children, .. }
        | UiNode::Collapsible { children, .. } => {
            for child in children {
                find_progress_nodes(child, out);
            }
        }
        UiNode::SplitPane { first, second, .. } => {
            find_progress_nodes(first, out);
            find_progress_nodes(second, out);
        }
        _ => {}
    }
}

#[test]
fn pacing_math_matches_t3_code_semantics() {
    let now = 1_700_000_000_000_u64;
    let seven_days_ms = 10_080_u64 * 60_000;
    let half_left = now + seven_days_ms / 2;
    let win = UsageLimitWindow {
        id: "weekly".to_owned(),
        kind: UsageWindowKind::Weekly,
        label: "Weekly".to_owned(),
        used_percent: 23.0,
        window_duration_mins: Some(10_080),
        resets_at_ms: Some(half_left),
    };
    let m = compute_window_metrics(&win, now);
    assert_eq!(m.remaining_pct, 77);
    assert_eq!(m.time_left_pct, Some(50));
    assert_eq!(m.pace, Some(PaceStatus::UnderPace));
    assert_eq!(m.reset_label.as_deref(), Some("3d 12h"));

    let ahead_win = UsageLimitWindow {
        used_percent: 70.0,
        ..win.clone()
    };
    assert_eq!(compute_window_metrics(&ahead_win, now).pace, Some(PaceStatus::Ahead));

    let on_pace_win = UsageLimitWindow {
        used_percent: 52.0,
        ..win
    };
    assert_eq!(compute_window_metrics(&on_pace_win, now).pace, Some(PaceStatus::OnPace));
    assert_eq!(format_reset_countdown(4 * 3_600_000 + 59 * 60_000), "4h 59m");
}

#[test]
fn mount_registers_view_and_slot_provider_and_unmount_cleans_up() {
    let host = FakeHost::default();
    block_on(api::mount(&host)).unwrap();
    assert_eq!(
        *host.shell_calls.lock().unwrap(),
        vec!["register_view".to_owned(), "register_slot_provider".to_owned()]
    );
    block_on(api::unmount(&host)).unwrap();
    assert_eq!(
        host.shell_calls.lock().unwrap().last().map(String::as_str),
        Some("unregister_plugin")
    );
}

#[test]
fn refresh_limits_renders_progress_with_marker_and_degrades_cleanly_when_offline() {
    let host = FakeHost::default();
    let now = crate::host::now_ms();
    *host.limits_res.lock().unwrap() = Some(UsageLimitsRes {
        snapshots: vec![UsageLimitSnapshot {
            source_id: "acp_alpha".to_owned(),
            source_label: "Alpha CLI".to_owned(),
            icon: None,
            host_id: "local".to_owned(),
            plan: Some("pro".to_owned()),
            checked_at_ms: now,
            windows: vec![UsageLimitWindow {
                id: "seven_day".to_owned(),
                kind: UsageWindowKind::Weekly,
                label: "Weekly".to_owned(),
                used_percent: 23.0,
                window_duration_mins: Some(10_080),
                resets_at_ms: Some(now + 3 * 86_400_000),
            }],
            detail: None,
        }],
    });
    let refreshed = block_on(api::dispatch(&host, services::USAGE, "refresh_limits", Value::Null))
        .unwrap();
    let parsed: UsageLimitsRes = serde_json::from_value(refreshed).unwrap();
    assert_eq!(parsed.snapshots.len(), 1);

    let surface_val =
        block_on(api::dispatch(&host, services::USAGE, "render_ui", Value::Null)).unwrap();
    let surface: UiSurface = serde_json::from_value(surface_val).unwrap();
    let mut progress_nodes = Vec::new();
    find_progress_nodes(&surface.root, &mut progress_nodes);
    assert_eq!(progress_nodes.len(), 1);
    if let UiNode::Progress {
        value,
        max,
        marker,
        ..
    } = progress_nodes[0]
    {
        assert_eq!(*value, 77);
        assert_eq!(*max, 100);
        assert!(marker.is_some());
    } else {
        unreachable!();
    }

    *host.limits_res.lock().unwrap() = None;
    let fallback = block_on(api::dispatch(&host, services::USAGE, "refresh_limits", Value::Null))
        .unwrap();
    let fallback_parsed: UsageLimitsRes = serde_json::from_value(fallback).unwrap();
    assert_eq!(fallback_parsed.snapshots.len(), 1);
}

#[test]
fn usage_recorded_updates_cost_and_tokens_tabs_and_cache_savings() {
    let host = FakeHost::default();
    *host.pricing.lock().unwrap() = Some(ModelPricing {
        input_per_m: 3.0,
        output_per_m: 15.0,
        cache_read_per_m: Some(0.3),
        cache_write_per_m: Some(3.75),
    });
    let rec = UsageRecord {
        timestamp_ms: crate::host::now_ms(),
        session_id: "sess-1".to_owned(),
        turn_id: 1,
        host_id: "local".to_owned(),
        provider_id: "direct_p".to_owned(),
        provider_label: Some("Direct Provider".to_owned()),
        model: "model-x".to_owned(),
        input_tokens: 1_000_000,
        cached_input_tokens: 500_000,
        cache_write_tokens: 0,
        output_tokens: 100_000,
        reasoning_tokens: 0,
        reported_cost_usd: None,
    };
    block_on(api::on_event(
        &host,
        topics::USAGE_RECORDED,
        serde_json::to_value(&rec).unwrap(),
    ))
    .unwrap();

    let summary =
        block_on(api::dispatch(&host, services::USAGE, "get_summary", Value::Null)).unwrap();
    assert_eq!(summary["turn_count"], 1);
    assert_eq!(summary["session_count"], 1);
    assert_eq!(summary["total_tokens"], 1_100_000);
    let cost = summary["total_cost_usd"].as_f64().unwrap();
    assert!((cost - 3.15).abs() < 0.01);
    let saved = summary["cache_savings_usd"].as_f64().unwrap();
    assert!((saved - 1.35).abs() < 0.01);

    for tab in ["cost", "tokens", "limits"] {
        let act = UiActionReq {
            surface_id: "nacho.usage.view".to_owned(),
            service: services::USAGE.to_owned(),
            plugin_id: "nacho.usage".to_owned(),
            action_id: "set_tab".to_owned(),
            payload: json!({ "tab": tab }),
        };
        block_on(api::dispatch(
            &host,
            services::USAGE,
            "ui_action",
            serde_json::to_value(&act).unwrap(),
        ))
        .unwrap();
        let rendered =
            block_on(api::dispatch(&host, services::USAGE, "render_ui", Value::Null)).unwrap();
        let surf: UiSurface = serde_json::from_value(rendered).unwrap();
        assert_eq!(surf.id, "nacho.usage.view");
    }

    let empty_agg = aggregate_records(
        &[],
        UsagePeriod::H24,
        1_700_000_000_000,
        &BTreeMap::new(),
        &BTreeMap::new(),
    );
    assert_eq!(empty_agg.buckets.len(), 24);
}
