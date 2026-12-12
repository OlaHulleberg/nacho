use std::collections::{BTreeMap, BTreeSet};

use nacho_contracts::model_catalog::ModelPricing;
use nacho_contracts::usage::{UsageLimitWindow, UsageRecord};

use crate::store::UsagePeriod;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PaceStatus {
    Ahead,
    OnPace,
    UnderPace,
}

impl PaceStatus {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Ahead => "Ahead of pace",
            Self::OnPace => "On pace",
            Self::UnderPace => "Under pace",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WindowMetrics {
    pub remaining_pct: u32,
    pub time_left_pct: Option<u32>,
    pub pace: Option<PaceStatus>,
    pub reset_label: Option<String>,
}

pub(crate) fn compute_window_metrics(win: &UsageLimitWindow, now_ms: u64) -> WindowMetrics {
    let used = win.used_percent.clamp(0.0, 100.0);
    let remaining_pct = (100.0 - used).round().clamp(0.0, 100.0) as u32;
    let reset_label = win
        .resets_at_ms
        .map(|at| format_reset_countdown(at.saturating_sub(now_ms)));
    let (time_left_pct, pace) = match (
        win.window_duration_mins.filter(|d| *d > 0),
        win.resets_at_ms,
    ) {
        (Some(dur_mins), Some(resets_at)) => {
            let dur_ms = f64::from(dur_mins) * 60_000.0;
            let rem_ms = resets_at.saturating_sub(now_ms) as f64;
            let elapsed = ((dur_ms - rem_ms) / dur_ms).clamp(0.0, 1.0);
            let time_left = ((1.0 - elapsed) * 100.0).round().clamp(0.0, 100.0) as u32;
            let delta = used - elapsed * 100.0;
            let status = if delta > 5.0 {
                PaceStatus::Ahead
            } else if delta < -5.0 {
                PaceStatus::UnderPace
            } else {
                PaceStatus::OnPace
            };
            (Some(time_left), Some(status))
        }
        _ => (None, None),
    };
    WindowMetrics {
        remaining_pct,
        time_left_pct,
        pace,
        reset_label,
    }
}

pub(crate) fn format_reset_countdown(rem_ms: u64) -> String {
    if rem_ms < 60_000 {
        return "now".to_owned();
    }
    let total_mins = rem_ms / 60_000;
    let days = total_mins / 1_440;
    let hours = (total_mins % 1_440) / 60;
    let mins = total_mins % 60;
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {mins}m")
    } else {
        format!("{mins}m")
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct TimeBucket {
    pub label: String,
    pub cost_usd: f64,
    pub tokens: u64,
}

#[derive(Debug, Clone)]
pub(crate) struct BreakdownRow {
    pub label: String,
    pub cost_usd: f64,
    pub tokens: u64,
    pub turns: usize,
    pub share_pct: f64,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct UsageSummary {
    pub total_cost_usd: f64,
    pub cache_savings_usd: f64,
    pub input_tokens: u64,
    pub cached_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    pub total_tokens: u64,
    pub session_count: usize,
    pub turn_count: usize,
    pub buckets: Vec<TimeBucket>,
    pub by_provider: Vec<BreakdownRow>,
    pub by_model: Vec<BreakdownRow>,
}

pub(crate) fn estimate_record_cost(
    rec: &UsageRecord,
    pricing: Option<&ModelPricing>,
) -> (f64, f64) {
    let savings = match pricing {
        Some(p) if rec.cached_input_tokens > 0 => {
            let read_rate = p.cache_read_per_m.unwrap_or(p.input_per_m);
            let saved_per_m = (p.input_per_m - read_rate).max(0.0);
            (rec.cached_input_tokens as f64 / 1_000_000.0) * saved_per_m
        }
        _ => 0.0,
    };
    if let Some(reported) = rec.reported_cost_usd
        && reported.is_finite()
        && reported >= 0.0
    {
        return (reported, savings);
    }
    let Some(p) = pricing else {
        return (0.0, 0.0);
    };
    let uncached = rec.input_tokens.saturating_sub(rec.cached_input_tokens);
    let read_rate = p.cache_read_per_m.unwrap_or(p.input_per_m);
    let write_rate = p.cache_write_per_m.unwrap_or(p.input_per_m);
    let cost = (uncached as f64 / 1_000_000.0) * p.input_per_m
        + (rec.cached_input_tokens as f64 / 1_000_000.0) * read_rate
        + (rec.cache_write_tokens as f64 / 1_000_000.0) * write_rate
        + ((rec.output_tokens + rec.reasoning_tokens) as f64 / 1_000_000.0) * p.output_per_m;
    (cost.max(0.0), savings)
}

pub(crate) fn record_total_tokens(rec: &UsageRecord) -> u64 {
    let uncached = rec.input_tokens.saturating_sub(rec.cached_input_tokens);
    uncached
        .saturating_add(rec.cached_input_tokens)
        .saturating_add(rec.cache_write_tokens)
        .saturating_add(rec.output_tokens)
        .saturating_add(rec.reasoning_tokens)
}

pub(crate) fn aggregate_records(
    records: &[UsageRecord],
    period: UsagePeriod,
    now_ms: u64,
    pricing_map: &BTreeMap<(String, String), ModelPricing>,
    provider_labels: &BTreeMap<String, String>,
) -> UsageSummary {
    let window_ms = period.duration_ms();
    let start_ms = now_ms.saturating_sub(window_ms);
    let bucket_count = period.bucket_count();
    let bucket_span = (window_ms / (bucket_count as u64)).max(1);
    let mut buckets = init_buckets(period, bucket_count);
    let mut sessions = BTreeSet::new();
    let mut providers: BTreeMap<String, (String, f64, u64, usize)> = BTreeMap::new();
    let mut models: BTreeMap<String, (f64, u64, usize)> = BTreeMap::new();
    let mut summary = UsageSummary::default();

    for rec in records {
        if now_ms > 0 && rec.timestamp_ms > 0 && rec.timestamp_ms < start_ms {
            continue;
        }
        let pricing = pricing_map.get(&(rec.provider_id.clone(), rec.model.clone()));
        let (cost, savings) = estimate_record_cost(rec, pricing);
        let tokens = record_total_tokens(rec);
        summary.total_cost_usd += cost;
        summary.cache_savings_usd += savings;
        summary.input_tokens += rec.input_tokens.saturating_sub(rec.cached_input_tokens);
        summary.cached_tokens += rec.cached_input_tokens;
        summary.cache_write_tokens += rec.cache_write_tokens;
        summary.output_tokens += rec.output_tokens;
        summary.reasoning_tokens += rec.reasoning_tokens;
        summary.total_tokens += tokens;
        summary.turn_count += 1;
        if !rec.session_id.is_empty() {
            sessions.insert(rec.session_id.clone());
        }
        let idx = bucket_index(rec.timestamp_ms, start_ms, bucket_span, bucket_count);
        buckets[idx].cost_usd += cost;
        buckets[idx].tokens += tokens;
        let p_label = rec
            .provider_label
            .clone()
            .or_else(|| provider_labels.get(&rec.provider_id).cloned())
            .unwrap_or_else(|| rec.provider_id.clone());
        let p_entry = providers
            .entry(rec.provider_id.clone())
            .or_insert_with(|| (p_label, 0.0, 0, 0));
        p_entry.1 += cost;
        p_entry.2 += tokens;
        p_entry.3 += 1;
        let model_key = if rec.model.trim().is_empty() {
            "unknown".to_owned()
        } else {
            rec.model.clone()
        };
        let m_entry = models.entry(model_key).or_insert((0.0, 0, 0));
        m_entry.0 += cost;
        m_entry.1 += tokens;
        m_entry.2 += 1;
    }

    summary.session_count = sessions.len();
    summary.buckets = buckets;
    summary.by_provider = rank_providers(providers, summary.total_cost_usd, summary.total_tokens);
    summary.by_model = rank_models(models, summary.total_cost_usd, summary.total_tokens);
    summary
}

fn init_buckets(period: UsagePeriod, count: usize) -> Vec<TimeBucket> {
    (0..count)
        .map(|idx| {
            let remaining = count.saturating_sub(1 + idx);
            let label = match period {
                UsagePeriod::H24 => {
                    if remaining == 0 {
                        "now".to_owned()
                    } else {
                        format!("-{remaining}h")
                    }
                }
                UsagePeriod::D7 | UsagePeriod::D30 => {
                    if remaining == 0 {
                        "today".to_owned()
                    } else {
                        format!("-{remaining}d")
                    }
                }
                UsagePeriod::D90 => {
                    let days = remaining * 3;
                    if days == 0 {
                        "today".to_owned()
                    } else {
                        format!("-{days}d")
                    }
                }
            };
            TimeBucket {
                label,
                cost_usd: 0.0,
                tokens: 0,
            }
        })
        .collect()
}

fn bucket_index(ts_ms: u64, start_ms: u64, span_ms: u64, count: usize) -> usize {
    if count == 0 {
        return 0;
    }
    let offset = ts_ms.saturating_sub(start_ms);
    let raw = (offset / span_ms) as usize;
    raw.min(count - 1)
}

fn rank_providers(
    map: BTreeMap<String, (String, f64, u64, usize)>,
    total_cost: f64,
    total_tokens: u64,
) -> Vec<BreakdownRow> {
    let mut rows: Vec<BreakdownRow> = map
        .into_values()
        .map(|(label, cost_usd, tokens, turns)| BreakdownRow {
            label,
            cost_usd,
            tokens,
            turns,
            share_pct: compute_share(cost_usd, total_cost, tokens, total_tokens),
        })
        .collect();
    sort_breakdown(&mut rows);
    rows
}

fn rank_models(
    map: BTreeMap<String, (f64, u64, usize)>,
    total_cost: f64,
    total_tokens: u64,
) -> Vec<BreakdownRow> {
    let mut rows: Vec<BreakdownRow> = map
        .into_iter()
        .map(|(label, (cost_usd, tokens, turns))| BreakdownRow {
            label,
            cost_usd,
            tokens,
            turns,
            share_pct: compute_share(cost_usd, total_cost, tokens, total_tokens),
        })
        .collect();
    sort_breakdown(&mut rows);
    rows
}

fn compute_share(cost: f64, total_cost: f64, tokens: u64, total_tokens: u64) -> f64 {
    if total_cost > 0.0 {
        (cost / total_cost * 100.0).clamp(0.0, 100.0)
    } else if total_tokens > 0 {
        (tokens as f64 / total_tokens as f64 * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    }
}

fn sort_breakdown(rows: &mut [BreakdownRow]) {
    rows.sort_by(|a, b| {
        b.cost_usd
            .total_cmp(&a.cost_usd)
            .then_with(|| b.tokens.cmp(&a.tokens))
            .then_with(|| a.label.cmp(&b.label))
    });
}

pub(crate) fn format_tokens(count: u64) -> String {
    if count >= 1_000_000_000 {
        format!("{:.1}B", count as f64 / 1_000_000_000.0)
    } else if count >= 1_000_000 {
        format!("{:.1}M", count as f64 / 1_000_000.0)
    } else if count >= 1_000 {
        format!("{:.1}K", count as f64 / 1_000.0)
    } else {
        count.to_string()
    }
}

pub(crate) fn format_usd(amount: f64) -> String {
    if !amount.is_finite() || amount <= 0.0 {
        "$0.00".to_owned()
    } else if amount < 0.01 {
        format!("${amount:.4}")
    } else {
        format!("${amount:.2}")
    }
}
