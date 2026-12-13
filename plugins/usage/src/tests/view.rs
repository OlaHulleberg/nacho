use super::{FakeHost, usage_action, usage_call};
use crate::api;
use crate::host::{block_on, now_ms};
use crate::math::aggregate_records;
use crate::store::{self, Breakdown, UsagePeriod, UsageTab};
use nacho_contracts::model_catalog::ModelPricing;
use nacho_contracts::usage::{UsageLimitsRes, UsageRecord};
use serde_json::{Value, json};

fn record(host: &FakeHost, age: u64, price: Option<f64>) {
    usage_call(
        host,
        "record_usage",
        json!({
            "timestamp_ms": now_ms() - age,
            "host_id": "local",
            "session_id": "one",
            "turn_id": 2,
            "provider_id": "studio",
            "model": "alpha",
            "input_tokens": 500,
            "cached_input_tokens": 100,
            "output_tokens": 40,
            "reported_cost_usd": price
        }),
    );
}

fn ui(host: &FakeHost, tab: &str) -> String {
    usage_action(host, "set_tab", json!({ "tab": tab }));
    usage_call(host, "render_ui", Value::Null).to_string()
}

#[test]
fn missing_unpriced_and_zero_cost_are_distinct() {
    let host = FakeHost::default();
    let empty = ui(&host, "cost");
    assert!(empty.contains("No activity"));
    assert!(!empty.contains("$0.00"));
    record(&host, 0, None);
    let unknown = ui(&host, "cost");
    assert!(unknown.contains("Pricing unavailable"));
    for tab in ["cost", "tokens"] {
        let view = ui(&host, tab);
        assert!(view.contains("Unpriced"));
        assert!(!view.contains("$0.00"));
        assert!(!view.contains("usage-trend"));
    }
    assert!(usage_call(&host, "get_summary", Value::Null)["total_cost_usd"].is_null());
    *host.pricing.lock().unwrap() = Some(ModelPricing {
        input_per_m: 0.0,
        output_per_m: 0.0,
        cache_read_per_m: None,
        cache_write_per_m: None,
    });
    let free = ui(&host, "cost");
    assert!(free.contains("$0.00"));
    assert!(free.contains("Zero cost reported"));
    assert!(!free.contains("usage-trend"));
    assert_eq!(
        usage_call(&host, "get_summary", Value::Null)["total_cost_usd"],
        0.0
    );
}

#[test]
fn call_counts_and_partial_costs_are_consistent_in_all_groupings() {
    let host = FakeHost::default();
    record(&host, 60_000, Some(2.45));
    record(&host, 0, None);
    let totals = usage_call(&host, "get_summary", Value::Null);
    assert_eq!(totals["turn_count"], 1);
    assert_eq!(totals["call_count"], 2);
    assert_eq!(totals["priced_call_count"], 1);
    assert_eq!(totals["total_tokens"], 1080);
    assert_eq!(totals["total_cost_usd"], 2.45);
    for grouping in ["model", "provider", "time"] {
        usage_action(&host, "set_breakdown", json!({"breakdown": grouping}));
        let view = ui(&host, "cost");
        assert!(view.contains("2 model calls"));
        assert!(view.contains("Known cost"));
        assert!(view.contains("1 of 2"));
        assert!(view.contains("$2.45*"));
        assert!(!view.contains("Turns"));
        assert!(!view.contains("$0.00"));
    }
}

#[test]
fn single_point_and_multiple_intervals_have_text_equivalents() {
    let host = FakeHost::default();
    record(&host, 60_000, Some(0.000001));
    for tab in ["tokens", "cost"] {
        let view = ui(&host, tab);
        assert!(view.contains("Last call"));
        assert!(view.contains(" UTC"));
        assert!(view.contains("<$0.0001"));
        assert!(!view.contains("usage-trend"));
    }
    record(&host, 60 * 3_600_000, Some(0.50));
    let view = ui(&host, "cost");
    assert!(view.contains("usage-trend"));
    assert!(view.contains("Daily cost by provider."));
    assert!(view.contains("2–3d ago: $0.50"));
    let view = ui(&host, "tokens");
    assert!(view.contains("Last 24h: 540"));
    assert!(view.contains("studio 540"));
}

#[test]
fn rolling_ranges_exclude_future_and_expired_records_and_label_their_units() {
    let host = FakeHost::default();
    let now = 1_700_000_000_000;
    record(&host, 0, Some(0.0));
    usage_action(&host, "set_breakdown", json!({"breakdown": "time"}));
    for (period, count, unit) in [
        (UsagePeriod::H24, 24, "Hour"),
        (UsagePeriod::D7, 7, "Day"),
        (UsagePeriod::D30, 30, "Day"),
        (UsagePeriod::D90, 30, "3 days"),
    ] {
        let start = now - period.duration_ms();
        let records = [start - 1, start, now, now + 1].map(|timestamp_ms| UsageRecord {
            timestamp_ms,
            input_tokens: 100,
            ..UsageRecord::default()
        });
        let summary = aggregate_records(
            &records,
            period,
            now,
            &Default::default(),
            &Default::default(),
        );
        assert_eq!(summary.buckets.len(), count);
        assert_eq!(summary.buckets[0].total.tokens, 100);
        assert_eq!(summary.buckets[count - 1].total.tokens, 100);
        assert_eq!(summary.total.tokens, 200);
        usage_action(&host, "set_period", json!({"period":period.as_str()}));
        let view = ui(&host, "cost");
        assert!(view.contains(&format!(r#""label":"{unit}""#)));
        assert!(!view.contains("usage-trend"));
    }
}

#[test]
fn limits_distinguish_an_unavailable_refresh_from_an_empty_result() {
    let host = FakeHost::default();
    assert!(ui(&host, "limits").contains("Check your available quota"));
    usage_action(&host, "refresh", Value::Null);
    let offline = ui(&host, "limits");
    assert!(offline.contains("Limits unavailable"));
    assert!(!offline.contains("No limits reported"));
    *host.limits_res.lock().unwrap() = Some(UsageLimitsRes::default());
    usage_action(&host, "refresh", Value::Null);
    let empty = ui(&host, "limits");
    assert!(empty.contains("Checked just now"));
    assert!(empty.contains("No limits reported"));
    assert!(!empty.contains("Limits unavailable"));
}

#[test]
fn shortcuts_cycle_visible_controls_only_in_the_active_usage_view() {
    let host = FakeHost::default();
    block_on(api::mount(&host)).unwrap();
    let bindings = host.bindings.lock().unwrap().clone();
    let cycle = |i: usize| {
        let binding = &bindings["bindings"][i];
        assert_eq!(binding["scope"], "outside_inputs");
        usage_action(
            &host,
            binding["action_id"].as_str().unwrap(),
            binding["payload"].clone(),
        );
        block_on(store::load_state(&host))
    };
    assert_eq!(cycle(0).tab, UsageTab::Limits);
    *host.active_view.lock().unwrap() = "usage".to_owned();
    assert_eq!(cycle(1).period, UsagePeriod::D7);
    assert_eq!(cycle(0).tab, UsageTab::Cost);
    for period in [
        UsagePeriod::D30,
        UsagePeriod::D90,
        UsagePeriod::H24,
        UsagePeriod::D7,
    ] {
        assert_eq!(cycle(1).period, period);
    }
    record(&host, 0, Some(1.0));
    for group in [Breakdown::Provider, Breakdown::Time, Breakdown::Model] {
        assert_eq!(cycle(2).breakdown, group);
    }
    assert_eq!(cycle(0).tab, UsageTab::Tokens);
    assert_eq!(cycle(0).tab, UsageTab::Limits);
}

#[test]
fn turn_identity_requires_a_host_session_pair_and_a_known_turn_id() {
    let calls = [
        ("local", "one", 1),
        ("local", "one", 1),
        ("remote", "one", 1),
        ("local", "two", 1),
        ("local", "two", 2),
        ("local", "two", 0),
        ("local", "", 7),
    ]
    .map(|(host, session, turn)| UsageRecord {
        timestamp_ms: 1_700_000_000_000,
        host_id: host.to_owned(),
        session_id: session.to_owned(),
        turn_id: turn,
        ..UsageRecord::default()
    });
    let summary = aggregate_records(
        &calls,
        UsagePeriod::D7,
        1_700_000_000_000,
        &Default::default(),
        &Default::default(),
    );
    assert_eq!(summary.total.calls, 7);
    assert_eq!(summary.session_count, 3);
    assert_eq!(summary.turn_count, 4);
}
