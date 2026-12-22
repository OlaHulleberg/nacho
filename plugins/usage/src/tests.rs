use std::collections::BTreeMap;

use nacho_contracts::model_catalog::ModelPricing;
use nacho_contracts::usage::UsageRecord;

use crate::math::aggregate_records;
use crate::store::UsagePeriod;

fn pricing_map() -> BTreeMap<(String, String), ModelPricing> {
    let pricing = ModelPricing {
        input_per_m: 3.0,
        output_per_m: 15.0,
        cache_read_per_m: Some(0.3),
        cache_write_per_m: Some(3.75),
    };
    ["anthropic", "acp_claude"]
        .into_iter()
        .map(|id| {
            (
                (id.to_owned(), "claude-sonnet-4-6".to_owned()),
                pricing.clone(),
            )
        })
        .collect()
}

#[test]
fn cached_and_cache_write_turns_account_tokens_and_cost_without_double_counting() {
    let now = 1_700_000_000_000;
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
        session_id: "sess-cli".to_owned(),
        turn_id: 2,
        provider_id: "acp_claude".to_owned(),
        provider_label: Some("Claude Code".to_owned()),
        input_tokens: 460_000,
        cached_input_tokens: 400_000,
        cache_write_tokens: 50_000,
        output_tokens: 20_000,
        ..direct_anthropic.clone()
    };
    let pricing_map = pricing_map();
    let summarize = |record| {
        aggregate_records(
            &[record],
            UsagePeriod::H24,
            now,
            &pricing_map,
            &BTreeMap::new(),
        )
    };

    let direct_summary = summarize(direct_anthropic);
    assert_eq!(direct_summary.input_tokens, 120_000);
    assert_eq!(direct_summary.cached_tokens, 500_000);
    assert_eq!(direct_summary.cache_write_tokens, 200_000);
    assert_eq!(direct_summary.output_tokens, 100_000);
    assert_eq!(direct_summary.total.tokens, 920_000);
    assert!((direct_summary.total.cost_usd - 2.76).abs() < 1e-6);
    assert!((direct_summary.cache_savings_usd - 1.35).abs() < 1e-6);

    let cli_summary = summarize(claude_cli);
    assert_eq!(cli_summary.input_tokens, 10_000);
    assert_eq!(cli_summary.cached_tokens, 400_000);
    assert_eq!(cli_summary.cache_write_tokens, 50_000);
    assert_eq!(cli_summary.output_tokens, 20_000);
    assert_eq!(cli_summary.total.tokens, 480_000);
    assert!((cli_summary.total.cost_usd - 0.6375).abs() < 1e-6);
    assert!((cli_summary.cache_savings_usd - 1.08).abs() < 1e-6);
}
