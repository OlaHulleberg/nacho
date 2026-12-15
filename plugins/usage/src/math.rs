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
    pub latest_ms: u64,
    pub total: Amount,
    pub providers: BTreeMap<String, Amount>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct BreakdownRow {
    pub provider_id: Option<String>,
    pub label: String,
    pub total: Amount,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Amount {
    pub cost_usd: f64,
    pub tokens: u64,
    pub calls: usize,
    pub priced_calls: usize,
}

impl Amount {
    pub(crate) fn cost_label(&self) -> String {
        match self.priced_calls {
            _ if self.calls == 0 => "—".to_owned(),
            0 => "Unpriced".to_owned(),
            n if n < self.calls => format!("{}*", format_usd(self.cost_usd)),
            _ => format_usd(self.cost_usd),
        }
    }

    fn add(&mut self, cost: Option<f64>, tokens: u64) {
        if let Some(value) = cost {
            self.cost_usd += value;
            self.priced_calls += 1;
        }
        self.tokens = self.tokens.saturating_add(tokens);
        self.calls += 1;
    }

    pub(crate) fn merge(&mut self, other: &Self) {
        self.cost_usd += other.cost_usd;
        self.tokens = self.tokens.saturating_add(other.tokens);
        self.calls = self.calls.saturating_add(other.calls);
        self.priced_calls = self.priced_calls.saturating_add(other.priced_calls);
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct UsageSummary {
    pub total: Amount,
    pub cache_savings_usd: f64,
    pub input_tokens: u64,
    pub cached_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    pub session_count: usize,
    pub turn_count: usize,
    pub buckets: Vec<TimeBucket>,
    pub by_provider: Vec<BreakdownRow>,
    pub by_model: Vec<BreakdownRow>,
}

fn uncached_input_tokens(rec: &UsageRecord) -> u64 {
    rec.input_tokens
        .saturating_sub(rec.cached_input_tokens)
        .saturating_sub(rec.cache_write_tokens)
}

pub(crate) fn estimate_record_cost(
    rec: &UsageRecord,
    pricing: Option<&ModelPricing>,
) -> (Option<f64>, f64) {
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
        return (Some(reported), savings);
    }
    let Some(p) = pricing else {
        return (None, 0.0);
    };
    let uncached = uncached_input_tokens(rec);
    let read_rate = p.cache_read_per_m.unwrap_or(p.input_per_m);
    let write_rate = p.cache_write_per_m.unwrap_or(p.input_per_m);
    let cost = (uncached as f64 / 1_000_000.0) * p.input_per_m
        + (rec.cached_input_tokens as f64 / 1_000_000.0) * read_rate
        + (rec.cache_write_tokens as f64 / 1_000_000.0) * write_rate
        + (rec.output_tokens.saturating_add(rec.reasoning_tokens) as f64 / 1_000_000.0)
            * p.output_per_m;
    ((cost.is_finite() && cost >= 0.0).then_some(cost), savings)
}

impl UsageSummary {
    fn add_record(&mut self, rec: &UsageRecord, cost: Option<f64>, savings: f64) -> u64 {
        let input = uncached_input_tokens(rec);
        let tokens = input
            .saturating_add(rec.cached_input_tokens)
            .saturating_add(rec.cache_write_tokens)
            .saturating_add(rec.output_tokens)
            .saturating_add(rec.reasoning_tokens);
        self.total.add(cost, tokens);
        self.cache_savings_usd += savings;
        self.input_tokens = self.input_tokens.saturating_add(input);
        self.cached_tokens = self.cached_tokens.saturating_add(rec.cached_input_tokens);
        self.cache_write_tokens = self
            .cache_write_tokens
            .saturating_add(rec.cache_write_tokens);
        self.output_tokens = self.output_tokens.saturating_add(rec.output_tokens);
        self.reasoning_tokens = self.reasoning_tokens.saturating_add(rec.reasoning_tokens);
        tokens
    }
}

impl BreakdownRow {
    fn provider(rec: &UsageRecord, labels: &BTreeMap<String, String>) -> Self {
        Self {
            provider_id: Some(rec.provider_id.clone()),
            label: rec
                .provider_label
                .clone()
                .or_else(|| labels.get(&rec.provider_id).cloned())
                .unwrap_or_else(|| rec.provider_id.clone()),
            ..Self::default()
        }
    }

    fn add_model(&mut self, id: &str, cost: Option<f64>, tokens: u64) {
        if self.total.calls == 0 {
            self.provider_id = Some(id.to_owned());
        } else if self.provider_id.as_deref() != Some(id) {
            self.provider_id = None;
        }
        self.total.add(cost, tokens);
    }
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
    let mut turns = BTreeSet::new();
    let mut providers = BTreeMap::new();
    let mut models = BTreeMap::new();
    let mut summary = UsageSummary::default();

    for rec in records {
        if now_ms > 0 && !(start_ms..=now_ms).contains(&rec.timestamp_ms) {
            continue;
        }
        let pricing = pricing_map.get(&(rec.provider_id.clone(), rec.model.clone()));
        let (cost, savings) = estimate_record_cost(rec, pricing);
        let tokens = summary.add_record(rec, cost, savings);
        if !rec.session_id.is_empty() {
            let session = (&rec.host_id, &rec.session_id);
            sessions.insert(session);
            if rec.turn_id > 0 {
                turns.insert((session, rec.turn_id));
            }
        }
        let idx = bucket_index(rec.timestamp_ms, start_ms, bucket_span, bucket_count);
        let bucket = &mut buckets[idx];
        bucket.latest_ms = bucket.latest_ms.max(rec.timestamp_ms);
        bucket.total.add(cost, tokens);
        bucket
            .providers
            .entry(rec.provider_id.clone())
            .or_default()
            .add(cost, tokens);
        providers
            .entry(&rec.provider_id)
            .or_insert_with(|| BreakdownRow::provider(rec, provider_labels))
            .total
            .add(cost, tokens);
        let name = if rec.model.trim().is_empty() {
            "unknown"
        } else {
            &rec.model
        };
        models
            .entry(name)
            .or_insert_with(|| BreakdownRow {
                label: name.to_owned(),
                ..BreakdownRow::default()
            })
            .add_model(&rec.provider_id, cost, tokens);
    }

    summary.session_count = sessions.len();
    summary.turn_count = turns.len();
    summary.buckets = buckets;
    summary.by_provider = providers.into_values().collect();
    summary.by_model = models.into_values().collect();
    summary
}

fn init_buckets(period: UsagePeriod, count: usize) -> Vec<TimeBucket> {
    (0..count)
        .map(|idx| {
            let remaining = count.saturating_sub(1 + idx);
            let label = match (period, remaining) {
                (UsagePeriod::H24, 0) => "Last hour".to_owned(),
                (UsagePeriod::D90, 0) => "Last 3 days".to_owned(),
                (_, 0) => "Last 24h".to_owned(),
                (UsagePeriod::H24, n) => format!("{n}–{}h ago", n + 1),
                (UsagePeriod::D90, n) => format!("{}–{}d ago", n * 3, (n + 1) * 3),
                (_, n) => format!("{n}–{}d ago", n + 1),
            };
            TimeBucket {
                label,
                ..TimeBucket::default()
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

pub(crate) fn format_tokens(count: u64) -> String {
    if count >= 1_000_000_000 {
        format!("{:.1}B", count as f64 / 1_000_000_000.0)
    } else if count >= 1_000_000 {
        format!("{:.1}M", count as f64 / 1_000_000.0)
    } else if count >= 1_000 {
        format!("{},{:03}", count / 1_000, count % 1_000)
    } else {
        count.to_string()
    }
}

pub(crate) fn format_usd(amount: f64) -> String {
    if amount == 0.0 {
        "$0.00".to_owned()
    } else if amount < 0.0001 {
        "<$0.0001".to_owned()
    } else if amount < 0.01 {
        format!("${amount:.4}")
    } else {
        format!("${amount:.2}")
    }
}
