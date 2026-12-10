use std::cmp::Ordering;
use std::collections::BTreeMap;

use nacho_contracts::sandbox::{
    LoadBalanceStrategy, SandboxBudgetPolicy, SandboxProbeRes, SandboxProvider,
    SandboxProviderView, SandboxRateCard, SandboxReadiness, SandboxUsageDelta,
    SandboxUsageSnapshot, UsageSource,
};

pub(crate) fn remaining_pct(limit: u64, used: u64) -> u8 {
    if limit == 0 {
        return 100;
    }
    let rem = limit.saturating_sub(used);
    ((rem.saturating_mul(100)) / limit).min(100) as u8
}

pub(crate) fn compute_remaining_pct(
    policy: &SandboxBudgetPolicy,
    usage: &SandboxUsageSnapshot,
) -> u8 {
    let mut min_pct: Option<u8> = None;
    let mut track = |pct: u8| {
        min_pct = Some(min_pct.map_or(pct, |cur| cur.min(pct)));
    };
    let vm_total = usage
        .reconciled_included_vm_seconds
        .or(policy.included_vm_seconds);
    if let (Some(total), Some(rem)) = (vm_total, usage.reconciled_remaining_vm_seconds)
        && total > 0
    {
        track(((rem.saturating_mul(100)) / total).min(100) as u8);
    } else if let Some(total) = policy.included_vm_seconds
        && total > 0
    {
        track(remaining_pct(total, usage.billed_vm_seconds));
    }
    if let Some(total) = policy.included_credits_cents
        && total > 0
    {
        track(remaining_pct(total, usage.estimated_spend_cents));
    }
    if let Some(total) = policy.included_vcpu_seconds
        && total > 0
    {
        track(remaining_pct(total, usage.vcpu_seconds));
    }
    if let Some(total) = policy.included_gib_seconds
        && total > 0
    {
        track(remaining_pct(total, usage.gib_seconds));
    }
    if let Some(total) = policy.included_disk_gb_seconds
        && total > 0
    {
        track(remaining_pct(total, usage.disk_gb_seconds));
    }
    min_pct.unwrap_or(100)
}

pub(crate) fn evaluate_eligibility(
    provider: &SandboxProvider,
    policy: &SandboxBudgetPolicy,
    usage: &SandboxUsageSnapshot,
) -> (bool, Option<String>) {
    if provider.readiness != SandboxReadiness::Ready {
        let reason = provider
            .status_detail
            .clone()
            .unwrap_or_else(|| "Provider is not ready".to_owned());
        return (false, Some(reason));
    }
    if !policy.enabled {
        return (false, Some("Disabled in sandbox pool".to_owned()));
    }
    if let Some(max_conc) = policy.max_concurrent
        && usage.active_instances >= max_conc
    {
        return (
            false,
            Some(format!(
                "At concurrency limit ({}/{max_conc})",
                usage.active_instances
            )),
        );
    }
    let rem = compute_remaining_pct(policy, usage);
    let used = 100_u8.saturating_sub(rem);
    let cap = policy.safety_margin_pct.min(100);
    if !policy.allow_overage && used >= cap {
        return (
            false,
            Some(format!(
                "Reached {used}% of included compute quota (cap {cap}%)"
            )),
        );
    }
    if policy.allow_overage
        && rem == 0
        && let Some(max_cents) = policy.max_overage_cents
        && usage.overage_spend_cents >= max_cents
    {
        return (
            false,
            Some(format!(
                "Reached monthly compute overage cap (${:.2}/${:.2})",
                usage.overage_spend_cents as f64 / 100.0,
                max_cents as f64 / 100.0
            )),
        );
    }
    (true, None)
}

pub(crate) fn apply_delta(
    usage: &mut SandboxUsageSnapshot,
    delta: &SandboxUsageDelta,
    policy: &SandboxBudgetPolicy,
    rate_card: &SandboxRateCard,
    period: &str,
) {
    if usage.period != period {
        *usage = SandboxUsageSnapshot {
            period: period.to_owned(),
            ..SandboxUsageSnapshot::default()
        };
    }
    let billed_vm = if delta.billed_vm_seconds > 0 {
        delta.billed_vm_seconds
    } else {
        ((delta.active_seconds as f64) * rate_card.vm_rate_multiplier.max(0.0)).round() as u64
    };
    let spend_cents = if delta.estimated_spend_cents > 0 {
        delta.estimated_spend_cents
    } else {
        estimate_spend_cents(delta, rate_card)
    };
    let was_exhausted = compute_remaining_pct(policy, usage) == 0;
    usage.active_seconds = usage.active_seconds.saturating_add(delta.active_seconds);
    usage.billed_vm_seconds = usage.billed_vm_seconds.saturating_add(billed_vm);
    usage.vcpu_seconds = usage.vcpu_seconds.saturating_add(delta.vcpu_seconds);
    usage.gib_seconds = usage.gib_seconds.saturating_add(delta.gib_seconds);
    usage.disk_gb_seconds = usage.disk_gb_seconds.saturating_add(delta.disk_gb_seconds);
    usage.estimated_spend_cents = usage.estimated_spend_cents.saturating_add(spend_cents);
    if let Some(rem) = usage.reconciled_remaining_vm_seconds {
        usage.reconciled_remaining_vm_seconds = Some(rem.saturating_sub(billed_vm));
    }
    usage.remaining_included_pct = compute_remaining_pct(policy, usage);
    if was_exhausted || usage.remaining_included_pct == 0 {
        usage.overage_spend_cents = usage.overage_spend_cents.saturating_add(spend_cents);
    }
}

fn estimate_spend_cents(delta: &SandboxUsageDelta, rate_card: &SandboxRateCard) -> u64 {
    if rate_card.hourly_cost_cents > 0.0 && delta.active_seconds > 0 {
        let cents = (delta.active_seconds as f64 / 3600.0) * rate_card.hourly_cost_cents;
        return cents.round() as u64;
    }
    let microcents = delta
        .vcpu_seconds
        .saturating_mul(rate_card.per_vcpu_sec_microcents)
        .saturating_add(
            delta
                .gib_seconds
                .saturating_mul(rate_card.per_gib_sec_microcents),
        )
        .saturating_add(
            delta
                .disk_gb_seconds
                .saturating_mul(rate_card.per_disk_gb_sec_microcents),
        );
    microcents / 1_000_000
}

pub(crate) fn apply_probe(
    usage: &mut SandboxUsageSnapshot,
    probe: &SandboxProbeRes,
    policy: &SandboxBudgetPolicy,
    period: &str,
    now_ms: u64,
) {
    if usage.period.is_empty() || usage.period != period {
        usage.period = period.to_owned();
    }
    usage.active_instances = probe.active_instances;
    if let Some(v) = probe.active_seconds {
        usage.active_seconds = v;
    }
    if let Some(v) = probe.billed_vm_seconds {
        usage.billed_vm_seconds = v;
    }
    if let Some(v) = probe.vcpu_seconds {
        usage.vcpu_seconds = v;
    }
    if let Some(v) = probe.gib_seconds {
        usage.gib_seconds = v;
    }
    if let Some(v) = probe.disk_gb_seconds {
        usage.disk_gb_seconds = v;
    }
    if let Some(v) = probe.estimated_spend_cents {
        usage.estimated_spend_cents = v;
    }
    if let Some(v) = probe.included_vm_seconds {
        usage.reconciled_included_vm_seconds = Some(v);
    }
    if let Some(v) = probe.remaining_vm_seconds {
        usage.reconciled_remaining_vm_seconds = Some(v);
    }
    if let Some(end) = &probe.period_end {
        usage.reconciled_period_end = Some(end.clone());
    }
    usage.note = probe.note.clone();
    usage.source = UsageSource::Reconciled;
    if now_ms > 0 {
        usage.checked_at_ms = Some(now_ms);
    }
    usage.remaining_included_pct = compute_remaining_pct(policy, usage);
}

pub(crate) struct SelectionInput<'a> {
    pub views: &'a [SandboxProviderView],
    pub strategy: LoadBalanceStrategy,
    pub pinned_id: Option<&'a str>,
    pub rr_counter: u64,
    pub session_counts: &'a BTreeMap<String, u64>,
    pub sticky_id: Option<&'a str>,
    pub exclude: &'a [String],
}

pub(crate) fn select_provider<'a>(input: &SelectionInput<'a>) -> Option<&'a SandboxProviderView> {
    if let Some(sticky) = input.sticky_id
        && !is_excluded(sticky, input.exclude)
        && let Some(view) = input
            .views
            .iter()
            .find(|v| v.provider.id == sticky && v.eligible)
    {
        return Some(view);
    }
    let eligible: Vec<&SandboxProviderView> = input
        .views
        .iter()
        .filter(|v| v.eligible && !is_excluded(&v.provider.id, input.exclude))
        .collect();
    if eligible.is_empty() {
        return None;
    }
    match input.strategy {
        LoadBalanceStrategy::Manual => input
            .pinned_id
            .and_then(|pin| eligible.iter().copied().find(|v| v.provider.id == pin))
            .or_else(|| eligible.first().copied()),
        LoadBalanceStrategy::RoundRobin => {
            let idx = (input.rr_counter as usize) % eligible.len();
            eligible.get(idx).copied()
        }
        LoadBalanceStrategy::PriorityFailover => eligible.into_iter().min_by(|a, b| {
            b.provider
                .priority
                .cmp(&a.provider.priority)
                .then_with(|| {
                    b.usage
                        .remaining_included_pct
                        .cmp(&a.usage.remaining_included_pct)
                })
                .then_with(|| a.provider.id.cmp(&b.provider.id))
        }),
        LoadBalanceStrategy::HeadroomWeighted => select_headroom_weighted(&eligible, input.session_counts),
    }
}

fn select_headroom_weighted<'a>(
    eligible: &[&'a SandboxProviderView],
    session_counts: &BTreeMap<String, u64>,
) -> Option<&'a SandboxProviderView> {
    eligible.iter().copied().min_by(|a, b| {
        let score_a = headroom_score(a, session_counts);
        let score_b = headroom_score(b, session_counts);
        score_b
            .cmp(&score_a)
            .then_with(|| b.provider.priority.cmp(&a.provider.priority))
            .then_with(|| a.provider.id.cmp(&b.provider.id))
    })
}

fn headroom_score(view: &SandboxProviderView, session_counts: &BTreeMap<String, u64>) -> u64 {
    let rem = u64::from(view.usage.remaining_included_pct.max(1));
    let weight = u64::from(view.budget.weight.max(1));
    let load = session_counts
        .get(&view.provider.id)
        .copied()
        .unwrap_or(0)
        .saturating_add(u64::from(view.usage.active_instances))
        .saturating_add(1);
    rem.saturating_mul(weight).saturating_mul(100) / load
}

fn is_excluded(id: &str, exclude: &[String]) -> bool {
    exclude.iter().any(|item| item == id)
}

pub(crate) fn order_provider(left: &SandboxProvider, right: &SandboxProvider) -> Ordering {
    right
        .priority
        .cmp(&left.priority)
        .then_with(|| left.id.cmp(&right.id))
}
