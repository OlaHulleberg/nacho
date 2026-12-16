#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::collections::BTreeMap;
use std::sync::Mutex;

use nacho_contracts::model_catalog::{CatalogLookupBatchReq, CatalogLookupReq, ModelPricing};
use nacho_contracts::services;
use nacho_contracts::storage::{KvGetReq, KvPutReq};
use nacho_contracts::timer::{CancelOwnerTimersReq, ScheduleTimerReq};
use nacho_contracts::topics;
use nacho_contracts::ui::{UiActionReq, UiNode, UiSurface};
use nacho_contracts::usage::{
    ReadUsageLimitsReq, UsageLimitSnapshot, UsageLimitWindow, UsageLimitsRes, UsageRecord,
    UsageWindowKind,
};
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture, block_on, decode, encode};
use crate::manifest::{ID, REFRESH_LIMITS_TOPIC, UI_SHELL_SERVICE};
use crate::math::{PaceStatus, aggregate_records, compute_window_metrics, format_reset_countdown};
use crate::store::UsagePeriod;

mod view;

struct FakeHost {
    kv: Mutex<BTreeMap<(String, String), Value>>,
    shell_calls: Mutex<Vec<String>>,
    emitted: Mutex<Vec<String>>,
    limits_res: Mutex<Option<UsageLimitsRes>>,
    limit_requests: Mutex<Vec<ReadUsageLimitsReq>>,
    active_services: Mutex<Option<Vec<String>>>,
    usage_providers: Mutex<BTreeMap<String, Option<UsageLimitsRes>>>,
    pricing: Mutex<Option<ModelPricing>>,
    pricing_by_key: Mutex<BTreeMap<(String, String), ModelPricing>>,
    catalog_calls: Mutex<usize>,
    catalog_batch_calls: Mutex<usize>,
    catalog_single_calls: Mutex<usize>,
    catalog_batch_unsupported: Mutex<bool>,
    timer_enabled: Mutex<bool>,
    scheduled_timers: Mutex<Vec<ScheduleTimerReq>>,
    cancelled_owners: Mutex<Vec<String>>,
    active_view: Mutex<String>,
    bindings: Mutex<Value>,
}

impl Default for FakeHost {
    fn default() -> Self {
        Self {
            kv: Mutex::new(BTreeMap::new()),
            shell_calls: Mutex::new(Vec::new()),
            emitted: Mutex::new(Vec::new()),
            limits_res: Mutex::new(None),
            limit_requests: Mutex::new(Vec::new()),
            active_services: Mutex::new(None),
            usage_providers: Mutex::new(BTreeMap::new()),
            pricing: Mutex::new(None),
            pricing_by_key: Mutex::new(BTreeMap::new()),
            catalog_calls: Mutex::new(0),
            catalog_batch_calls: Mutex::new(0),
            catalog_single_calls: Mutex::new(0),
            catalog_batch_unsupported: Mutex::new(false),
            timer_enabled: Mutex::new(true),
            scheduled_timers: Mutex::new(Vec::new()),
            cancelled_owners: Mutex::new(Vec::new()),
            active_view: Mutex::new(String::new()),
            bindings: Mutex::new(Value::Null),
        }
    }
}

impl FakeHost {
    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match (service, method) {
            (services::STORAGE, "kv_get") => self.kv_get(input),
            (services::STORAGE, "kv_put") => self.kv_put(input),
            (UI_SHELL_SERVICE, "get_state") => {
                Ok(json!({ "active_view": *self.active_view.lock().unwrap() }))
            }
            (services::UI, "register_keybindings") => {
                *self.bindings.lock().unwrap() = input;
                Ok(Value::Null)
            }
            (services::UI, "unregister_plugin") => {
                *self.bindings.lock().unwrap() = Value::Null;
                Ok(Value::Null)
            }
            (UI_SHELL_SERVICE, _) => {
                self.shell_calls.lock().unwrap().push(method.to_owned());
                Ok(Value::Null)
            }
            (services::KERNEL_CONTROL, "status") => self.kernel_status(),
            (services::ACP_REMOTE, "read_usage_limits") => self.read_acp_limits(input),
            (svc, "read_usage_limits") if svc.starts_with(services::USAGE_LIMITS_PREFIX) => {
                self.read_provider_limits(svc, input)
            }
            (services::MODEL_CATALOG, "lookup") => self.catalog_lookup(input),
            (services::MODEL_CATALOG, "lookup_batch") => self.catalog_lookup_batch(input),
            (services::TIMER, "schedule") => self.schedule_timer(input),
            (services::TIMER, "cancel_owner") => self.cancel_owner(input),
            _ => Err(HostError::new("unavailable", "service unavailable")),
        }
    }

    fn kv_get(&self, input: Value) -> Result<Value, HostError> {
        let req: KvGetReq = decode(input)?;
        let val = self
            .kv
            .lock()
            .unwrap()
            .get(&(req.namespace, req.key))
            .cloned();
        Ok(json!({ "value": val }))
    }

    fn kv_put(&self, input: Value) -> Result<Value, HostError> {
        let req: KvPutReq = decode(input)?;
        self.kv
            .lock()
            .unwrap()
            .insert((req.namespace, req.key), req.value);
        Ok(Value::Null)
    }

    fn kernel_status(&self) -> Result<Value, HostError> {
        match self.active_services.lock().unwrap().clone() {
            Some(list) => Ok(json!({ "active_services": list })),
            None => Err(HostError::new("unavailable", "kernel_control unavailable")),
        }
    }

    fn read_acp_limits(&self, input: Value) -> Result<Value, HostError> {
        let req: ReadUsageLimitsReq = decode(input)?;
        self.limit_requests.lock().unwrap().push(req);
        match self.limits_res.lock().unwrap().clone() {
            Some(r) => encode(&r),
            None => Err(HostError::new("unavailable", "acp_remote disabled")),
        }
    }

    fn read_provider_limits(&self, svc: &str, input: Value) -> Result<Value, HostError> {
        let req: ReadUsageLimitsReq = decode(input)?;
        self.limit_requests.lock().unwrap().push(req);
        let entry = self.usage_providers.lock().unwrap().get(svc).cloned();
        match entry {
            Some(Some(r)) => encode(&r),
            _ => Err(HostError::new("unavailable", "usage provider failed")),
        }
    }

    fn resolve_pricing(&self, provider_id: &str, model: &str) -> Option<ModelPricing> {
        self.pricing_by_key
            .lock()
            .unwrap()
            .get(&(provider_id.to_owned(), model.to_owned()))
            .cloned()
            .or_else(|| self.pricing.lock().unwrap().clone())
    }

    fn catalog_lookup(&self, input: Value) -> Result<Value, HostError> {
        *self.catalog_calls.lock().unwrap() += 1;
        *self.catalog_single_calls.lock().unwrap() += 1;
        let req: CatalogLookupReq = decode(input)?;
        let p = self.resolve_pricing(&req.provider_id, &req.model);
        Ok(json!({
            "capabilities": p.map(|pricing| json!({ "pricing": pricing }))
        }))
    }

    fn catalog_lookup_batch(&self, input: Value) -> Result<Value, HostError> {
        *self.catalog_calls.lock().unwrap() += 1;
        *self.catalog_batch_calls.lock().unwrap() += 1;
        if *self.catalog_batch_unsupported.lock().unwrap() {
            return Err(HostError::new(
                "unknown_method",
                "unsupported call service.model_catalog.lookup_batch",
            ));
        }
        let req: CatalogLookupBatchReq = decode(input)?;
        let items: Vec<Value> = req
            .queries
            .into_iter()
            .map(|q| {
                let p = self.resolve_pricing(&q.provider_id, &q.model);
                json!({
                    "capabilities": p.map(|pricing| json!({ "pricing": pricing }))
                })
            })
            .collect();
        Ok(json!({ "items": items }))
    }

    fn schedule_timer(&self, input: Value) -> Result<Value, HostError> {
        if !*self.timer_enabled.lock().unwrap() {
            return Err(HostError::new("unavailable", "timer disabled"));
        }
        let req: ScheduleTimerReq = decode(input)?;
        let timer_id = req.timer_id.clone().unwrap_or_else(|| "t-1".to_owned());
        let delay_ms = req.delay_ms;
        self.scheduled_timers.lock().unwrap().push(req);
        Ok(json!({ "timer_id": timer_id, "delay_ms": delay_ms }))
    }

    fn cancel_owner(&self, input: Value) -> Result<Value, HostError> {
        let req: CancelOwnerTimersReq = decode(input)?;
        self.cancelled_owners
            .lock()
            .unwrap()
            .push(req.owner_plugin_id);
        Ok(json!({ "cancelled": 1 }))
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
    assert_eq!(host.bindings.lock().unwrap()["plugin_id"], "nacho.usage");
    block_on(api::unmount(&host)).unwrap();
    assert!(host.bindings.lock().unwrap().is_null());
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
            banked_resets: Some(2),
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

#[test]
fn balances_round_trip_and_render_once_per_account() {
    for (count, expected) in [
        (None, None),
        (Some(0), Some("0 banked resets")),
        (Some(1), Some("1 banked reset")),
        (Some(2), Some("2 banked resets")),
    ] {
        let host = FakeHost::default();
        let mut snapshot: UsageLimitSnapshot = serde_json::from_value(json!({
            "source_id": "source",
            "source_label": "Source",
            "windows": [
                { "id": "a", "label": "Session", "used_percent": 35 },
                { "id": "b", "label": "Weekly", "used_percent": 12 }
            ]
        }))
        .unwrap();
        assert_eq!(snapshot.banked_resets, None);
        snapshot.banked_resets = count;
        *host.limits_res.lock().unwrap() = Some(UsageLimitsRes {
            snapshots: vec![snapshot],
        });
        usage_call(&host, "refresh_limits", Value::Null);
        let rendered = usage_call(&host, "render_ui", Value::Null);
        let serialized = rendered.to_string();
        assert_eq!(
            serialized.matches("banked reset").count(),
            usize::from(expected.is_some())
        );
        if let Some(label) = expected {
            assert!(serialized.contains(label));
        }
        let surface: UiSurface = serde_json::from_value(rendered).unwrap();
        let mut progress = Vec::new();
        find_progress_nodes(&surface.root, &mut progress);
        assert_eq!(progress.len(), 2);
        assert!(matches!(
            progress[0],
            UiNode::Progress {
                value: 65,
                marker: None,
                ..
            }
        ));
        assert!(matches!(
            progress[1],
            UiNode::Progress {
                value: 88,
                marker: None,
                ..
            }
        ));
    }
}

fn usage_call(host: &FakeHost, method: &str, payload: Value) -> Value {
    block_on(api::dispatch(host, services::USAGE, method, payload)).unwrap()
}

fn usage_action(host: &FakeHost, action: &str, payload: Value) -> Value {
    usage_call(
        host,
        "ui_action",
        json!({
            "surface_id": "nacho.usage.view",
            "service": services::USAGE,
            "plugin_id": "nacho.usage",
            "action_id": action,
            "payload": payload,
        }),
    )
}

#[test]
fn ranking_share_and_breakdown_follow_the_selected_metric() {
    let host = FakeHost::default();
    for (provider, tokens, cost) in [("Alpha", 10, 4.0), ("Beta", 90, 1.0)] {
        usage_call(
            &host,
            "record_usage",
            json!({
                "timestamp_ms": crate::host::now_ms(),
                "provider_id": provider,
                "session_id": "session",
                "model": format!("model-{provider}"),
                "input_tokens": tokens,
                "reported_cost_usd": cost,
            }),
        );
    }
    for (tab, first, second, share) in [
        ("cost", "model-Alpha", "model-Beta", "80.0%"),
        ("tokens", "model-Beta", "model-Alpha", "90.0%"),
    ] {
        usage_action(&host, "set_tab", json!({ "tab": tab }));
        let ui = usage_call(&host, "render_ui", Value::Null).to_string();
        assert!(ui.find(first).unwrap() < ui.find(second).unwrap());
        assert!(ui.contains(share));
        assert!(!ui.contains("image/svg+xml"));
        assert!(ui.contains("Last call"));
    }
    for (period, interval) in [
        ("24h", "Last hour"),
        ("7d", "Last 24h"),
        ("30d", "Last 24h"),
        ("90d", "Last 3 days"),
    ] {
        usage_action(&host, "set_period", json!({ "period": period }));
        usage_action(&host, "set_breakdown", json!({ "breakdown": "time" }));
        let ui = usage_call(&host, "render_ui", Value::Null).to_string();
        assert!(ui.contains(interval));
        assert!(ui.contains("100.0%"));
        assert!(!ui.contains("model-Alpha"));
    }
    let response = usage_action(&host, "set_breakdown", json!({ "breakdown": "other" }));
    assert_eq!(response["ok"], false);
}

#[test]
fn trend_buckets_match_totals_and_preserve_shared_model_identity() {
    let now = 1_700_000_000_000;
    let records: Vec<_> = [
        ("first", 0),
        ("second", 86_400_001),
        ("third", 8 * 86_400_000),
    ]
    .into_iter()
    .map(|(id, age)| UsageRecord {
        timestamp_ms: now - age,
        provider_id: id.to_owned(),
        model: "shared".to_owned(),
        input_tokens: 110,
        cached_input_tokens: 10,
        reasoning_tokens: 5,
        reported_cost_usd: Some(1.25),
        ..UsageRecord::default()
    })
    .collect();
    let summary = aggregate_records(
        &records,
        UsagePeriod::D7,
        now,
        &BTreeMap::new(),
        &BTreeMap::new(),
    );
    assert_eq!(summary.by_model.len(), 1);
    assert_eq!(summary.by_model[0].provider_id, None);
    assert_eq!(summary.by_model[0].total.tokens, 230);
    assert_eq!(summary.buckets[6].providers["first"].cost_usd, 1.25);
    assert_eq!(summary.buckets[6].total.tokens, 115);
    assert_eq!(summary.buckets[5].providers["second"].tokens, 115);
    assert_eq!(summary.total.cost_usd, 2.5);
}

#[test]
fn cached_and_cache_write_turns_account_tokens_and_cost_without_double_counting() {
    let now = 1_700_000_000_000;
    let pricing = ModelPricing {
        input_per_m: 3.0,
        output_per_m: 15.0,
        cache_read_per_m: Some(0.3),
        cache_write_per_m: Some(3.75),
    };
    let direct_anthropic = UsageRecord {
        timestamp_ms: now,
        session_id: "sess-direct".to_owned(),
        turn_id: 1,
        host_id: "local".to_owned(),
        provider_id: "anthropic".to_owned(),
        provider_label: Some("Anthropic".to_owned()),
        model: "claude-sonnet-4-6".to_owned(),
        input_tokens: 820_000,
        cached_input_tokens: 500_000,
        cache_write_tokens: 200_000,
        output_tokens: 100_000,
        reasoning_tokens: 0,
        reported_cost_usd: None,
    };
    let claude_cli = UsageRecord {
        timestamp_ms: now,
        session_id: "sess-cli".to_owned(),
        turn_id: 2,
        host_id: "local".to_owned(),
        provider_id: "acp_claude".to_owned(),
        provider_label: Some("Claude Code".to_owned()),
        model: "claude-sonnet-4-6".to_owned(),
        input_tokens: 460_000,
        cached_input_tokens: 400_000,
        cache_write_tokens: 50_000,
        output_tokens: 20_000,
        reasoning_tokens: 0,
        reported_cost_usd: None,
    };
    let pricing_map = BTreeMap::from([
        (
            ("anthropic".to_owned(), "claude-sonnet-4-6".to_owned()),
            pricing.clone(),
        ),
        (
            ("acp_claude".to_owned(), "claude-sonnet-4-6".to_owned()),
            pricing,
        ),
    ]);

    let direct_summary = aggregate_records(
        &[direct_anthropic],
        UsagePeriod::H24,
        now,
        &pricing_map,
        &BTreeMap::new(),
    );
    assert_eq!(direct_summary.input_tokens, 120_000);
    assert_eq!(direct_summary.cached_tokens, 500_000);
    assert_eq!(direct_summary.cache_write_tokens, 200_000);
    assert_eq!(direct_summary.output_tokens, 100_000);
    assert_eq!(direct_summary.total.tokens, 920_000);
    assert!((direct_summary.total.cost_usd - 2.76).abs() < 1e-6);
    assert!((direct_summary.cache_savings_usd - 1.35).abs() < 1e-6);

    let cli_summary = aggregate_records(
        &[claude_cli],
        UsagePeriod::H24,
        now,
        &pricing_map,
        &BTreeMap::new(),
    );
    assert_eq!(cli_summary.input_tokens, 10_000);
    assert_eq!(cli_summary.cached_tokens, 400_000);
    assert_eq!(cli_summary.cache_write_tokens, 50_000);
    assert_eq!(cli_summary.output_tokens, 20_000);
    assert_eq!(cli_summary.total.tokens, 480_000);
    assert!((cli_summary.total.cost_usd - 0.6375).abs() < 1e-6);
    assert!((cli_summary.cache_savings_usd - 1.08).abs() < 1e-6);
}

#[test]
fn render_ui_skips_pricing_lookup_on_limits_tab() {
    let host = FakeHost::default();
    usage_call(
        &host,
        "record_usage",
        json!({
            "timestamp_ms": crate::host::now_ms(),
            "session_id": "sess-1",
            "provider_id": "direct_p",
            "model": "model-x",
            "input_tokens": 100,
            "output_tokens": 20,
        }),
    );
    usage_action(&host, "set_tab", json!({ "tab": "limits" }));
    usage_call(&host, "render_ui", Value::Null);
    assert_eq!(*host.catalog_calls.lock().unwrap(), 0);

    usage_action(&host, "set_tab", json!({ "tab": "cost" }));
    usage_call(&host, "render_ui", Value::Null);
    assert_eq!(*host.catalog_calls.lock().unwrap(), 1);
}

#[test]
fn refresh_limits_with_harness_id_merges_without_overwriting_other_harnesses() {
    let host = FakeHost::default();
    let alpha_v1 = UsageLimitSnapshot {
        source_id: "acp_alpha".to_owned(),
        source_label: "Alpha".to_owned(),
        host_id: "local".to_owned(),
        plan: Some("pro".to_owned()),
        ..UsageLimitSnapshot::default()
    };
    let beta = UsageLimitSnapshot {
        source_id: "acp_beta".to_owned(),
        source_label: "Beta".to_owned(),
        host_id: "local".to_owned(),
        plan: Some("max".to_owned()),
        ..UsageLimitSnapshot::default()
    };
    *host.limits_res.lock().unwrap() = Some(UsageLimitsRes {
        snapshots: vec![alpha_v1, beta],
    });
    usage_call(&host, "refresh_limits", Value::Null);

    let alpha_v2 = UsageLimitSnapshot {
        source_id: "acp_alpha".to_owned(),
        source_label: "Alpha".to_owned(),
        host_id: "local".to_owned(),
        plan: Some("team".to_owned()),
        ..UsageLimitSnapshot::default()
    };
    *host.limits_res.lock().unwrap() = Some(UsageLimitsRes {
        snapshots: vec![alpha_v2],
    });
    usage_call(
        &host,
        "refresh_limits",
        json!({ "harness_id": "alpha", "force": true }),
    );

    let stored: UsageLimitsRes =
        serde_json::from_value(usage_call(&host, "get_limits", Value::Null)).unwrap();
    assert_eq!(stored.snapshots.len(), 2);
    assert_eq!(stored.snapshots[0].source_id, "acp_alpha");
    assert_eq!(stored.snapshots[0].plan.as_deref(), Some("team"));
    assert_eq!(stored.snapshots[1].source_id, "acp_beta");
    assert_eq!(stored.snapshots[1].plan.as_deref(), Some("max"));
}

#[test]
fn dynamic_discovery_combines_usage_limit_providers_deduplicates_and_degrades_cleanly() {
    let host = FakeHost::default();
    let now = crate::host::now_ms();
    *host.active_services.lock().unwrap() = Some(vec![
        services::ACP_REMOTE.to_owned(),
        "service.usage_limits.provider_a".to_owned(),
        "service.usage_limits.provider_b".to_owned(),
        "service.usage_limits.failing".to_owned(),
    ]);
    *host.limits_res.lock().unwrap() = Some(UsageLimitsRes {
        snapshots: vec![UsageLimitSnapshot {
            source_id: "acp_alpha".to_owned(),
            source_label: "Alpha".to_owned(),
            host_id: "local".to_owned(),
            checked_at_ms: now,
            windows: vec![UsageLimitWindow {
                id: "session".to_owned(),
                kind: UsageWindowKind::Session,
                label: "Session".to_owned(),
                used_percent: 20.0,
                window_duration_mins: Some(300),
                resets_at_ms: Some(now + 3_600_000),
            }],
            ..UsageLimitSnapshot::default()
        }],
    });
    let mut map = host.usage_providers.lock().unwrap();
    map.insert(
        "service.usage_limits.provider_a".to_owned(),
        Some(UsageLimitsRes {
            snapshots: vec![
                UsageLimitSnapshot {
                    source_id: "provider_a".to_owned(),
                    source_label: "Provider A".to_owned(),
                    host_id: "direct".to_owned(),
                    checked_at_ms: now,
                    windows: vec![UsageLimitWindow {
                        id: "rolling".to_owned(),
                        kind: UsageWindowKind::Session,
                        label: "5-hour rolling".to_owned(),
                        used_percent: 30.0,
                        window_duration_mins: Some(300),
                        resets_at_ms: Some(now + 7_200_000),
                    }],
                    ..UsageLimitSnapshot::default()
                },
                UsageLimitSnapshot {
                    source_id: "acp_alpha".to_owned(),
                    source_label: "Alpha Duplicate".to_owned(),
                    host_id: "local".to_owned(),
                    checked_at_ms: now,
                    windows: Vec::new(),
                    ..UsageLimitSnapshot::default()
                },
            ],
        }),
    );
    map.insert(
        "service.usage_limits.provider_b".to_owned(),
        Some(UsageLimitsRes {
            snapshots: Vec::new(),
        }),
    );
    map.insert("service.usage_limits.failing".to_owned(), None);
    drop(map);

    let refreshed: UsageLimitsRes =
        serde_json::from_value(usage_call(&host, "refresh_limits", Value::Null)).unwrap();
    assert_eq!(refreshed.snapshots.len(), 2);
    let alpha = refreshed
        .snapshots
        .iter()
        .find(|s| s.source_id == "acp_alpha")
        .unwrap();
    assert_eq!(alpha.windows.len(), 1);
    let provider_a = refreshed
        .snapshots
        .iter()
        .find(|s| s.source_id == "provider_a")
        .unwrap();
    assert_eq!(provider_a.host_id, "direct");
    assert_eq!(provider_a.windows[0].used_percent, 30.0);

    *host.active_services.lock().unwrap() = Some(vec![services::STORAGE.to_owned()]);
    let empty_res: UsageLimitsRes =
        serde_json::from_value(usage_call(&host, "refresh_limits", Value::Null)).unwrap();
    assert!(empty_res.snapshots.is_empty());
    let state = block_on(crate::store::load_state(&host));
    assert!(!state.status_is_error);
}

fn seed_priced_usage(host: &FakeHost) {
    let mut prices = host.pricing_by_key.lock().unwrap();
    prices.insert(
        ("alpha".to_owned(), "model-a".to_owned()),
        ModelPricing {
            input_per_m: 2.0,
            output_per_m: 10.0,
            cache_read_per_m: None,
            cache_write_per_m: None,
        },
    );
    prices.insert(
        ("beta".to_owned(), "model-b".to_owned()),
        ModelPricing {
            input_per_m: 4.0,
            output_per_m: 20.0,
            cache_read_per_m: None,
            cache_write_per_m: None,
        },
    );
    prices.insert(
        ("gamma".to_owned(), "model-c".to_owned()),
        ModelPricing {
            input_per_m: 1.0,
            output_per_m: 5.0,
            cache_read_per_m: None,
            cache_write_per_m: None,
        },
    );
    drop(prices);
    let now = crate::host::now_ms();
    for (provider_id, model) in [
        ("alpha", "model-a"),
        ("acp_beta", "model-b"),
        ("gamma", "model-c"),
    ] {
        usage_call(
            host,
            "record_usage",
            json!({
                "timestamp_ms": now,
                "session_id": "sess-batch",
                "provider_id": provider_id,
                "model": model,
                "input_tokens": 500_000,
                "output_tokens": 100_000,
            }),
        );
    }
}

#[test]
fn load_pricing_map_uses_single_lookup_batch_call_for_multiple_models() {
    let host = FakeHost::default();
    seed_priced_usage(&host);
    usage_action(&host, "set_tab", json!({ "tab": "cost" }));

    let summary = usage_call(&host, "get_summary", Value::Null);
    assert_eq!(*host.catalog_batch_calls.lock().unwrap(), 1);
    assert_eq!(*host.catalog_single_calls.lock().unwrap(), 0);
    let cost = summary["total_cost_usd"].as_f64().unwrap();
    assert!((cost - 7.0).abs() < 1e-6);
}

#[test]
fn load_pricing_map_falls_back_to_lookup_on_unknown_method() {
    let host = FakeHost::default();
    *host.catalog_batch_unsupported.lock().unwrap() = true;
    seed_priced_usage(&host);
    usage_action(&host, "set_tab", json!({ "tab": "cost" }));

    let summary = usage_call(&host, "get_summary", Value::Null);
    assert_eq!(*host.catalog_batch_calls.lock().unwrap(), 1);
    assert_eq!(*host.catalog_single_calls.lock().unwrap(), 3);
    let cost = summary["total_cost_usd"].as_f64().unwrap();
    assert!((cost - 7.0).abs() < 1e-6);
}

fn seed_alpha_limit(host: &FakeHost) {
    *host.limits_res.lock().unwrap() = Some(UsageLimitsRes {
        snapshots: vec![UsageLimitSnapshot {
            source_id: "acp_alpha".to_owned(),
            source_label: "Alpha".to_owned(),
            host_id: "local".to_owned(),
            checked_at_ms: crate::host::now_ms(),
            ..UsageLimitSnapshot::default()
        }],
    });
}

fn rewind_limits_checked_at(host: &FakeHost, checked_at_ms: u64) {
    let mut cached = block_on(crate::store::load_limits(host));
    cached.checked_at_ms = checked_at_ms;
    block_on(crate::store::save_limits(host, &cached)).unwrap();
    let mut state = block_on(crate::store::load_state(host));
    state.auto_refreshed_at_ms = Some(checked_at_ms);
    state.refreshed_at_ms = Some(checked_at_ms);
    block_on(crate::store::save_state(host, &state)).unwrap();
}

#[test]
fn open_usage_refreshes_limits_in_background_on_any_tab() {
    let host = FakeHost::default();
    seed_alpha_limit(&host);

    usage_action(&host, "set_tab", json!({ "tab": "cost" }));
    let _ = usage_call(&host, "render_ui", Value::Null);
    assert!(host.limit_requests.lock().unwrap().is_empty());

    let timers = host.scheduled_timers.lock().unwrap().clone();
    assert_eq!(timers.len(), 1);
    assert_eq!(timers[0].timer_id.as_deref(), Some(REFRESH_LIMITS_TOPIC));
    assert_eq!(timers[0].delay_ms, 0);
    assert_eq!(timers[0].owner_plugin_id, ID);
    assert_eq!(timers[0].payload["force"], json!(true));

    usage_action(&host, "set_tab", json!({ "tab": "limits" }));
    let loading_view = usage_call(&host, "render_ui", Value::Null).to_string();
    assert!(loading_view.contains("Refreshing limits in the background"));
    assert_eq!(host.scheduled_timers.lock().unwrap().len(), 1);

    block_on(api::on_event(
        &host,
        &timers[0].topic,
        timers[0].payload.clone(),
    ))
    .unwrap();
    let reqs = host.limit_requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 1);
    assert!(reqs[0].force);

    let fresh_view = usage_call(&host, "render_ui", Value::Null).to_string();
    assert!(fresh_view.contains("Checked just now"));
    assert!(!fresh_view.contains("Refreshing…"));

    block_on(api::unmount(&host)).unwrap();
    assert_eq!(*host.cancelled_owners.lock().unwrap(), vec![ID]);
}

#[test]
fn open_usage_skips_auto_refresh_within_five_minutes_and_refreshes_after() {
    let host = FakeHost::default();
    seed_alpha_limit(&host);

    let _ = usage_call(&host, "refresh_limits", Value::Null);
    assert!(!host.limit_requests.lock().unwrap()[0].force);

    let now = crate::host::now_ms();
    rewind_limits_checked_at(&host, now.saturating_sub(4 * 60 * 1_000));
    let _ = usage_call(&host, "render_ui", Value::Null);
    assert!(host.scheduled_timers.lock().unwrap().is_empty());

    rewind_limits_checked_at(&host, now.saturating_sub(5 * 60 * 1_000 + 1_000));
    let refreshing_view = usage_call(&host, "render_ui", Value::Null).to_string();
    assert!(refreshing_view.contains("Refreshing…"));
    assert_eq!(host.scheduled_timers.lock().unwrap().len(), 1);

    usage_action(&host, "refresh", json!({ "force": true }));
    let reqs = host.limit_requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 2);
    assert!(reqs[1].force);
}
