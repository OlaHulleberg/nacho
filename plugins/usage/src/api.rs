use std::collections::{BTreeMap, BTreeSet};

use nacho_contracts::model_catalog::{
    CatalogLookupBatchReq, CatalogLookupBatchRes, CatalogLookupReq, CatalogLookupRes, ModelPricing,
};
use nacho_contracts::protocol::ParallelCall;
use nacho_contracts::providers::ProviderStateRes;
use nacho_contracts::services;
use nacho_contracts::timer::{CancelOwnerTimersReq, ScheduleTimerReq};
use nacho_contracts::topics;
use nacho_contracts::ui::{UiActionReq, UiActionRes, UiSurface};
use nacho_contracts::usage::{
    READ_USAGE_LIMITS_METHOD, ReadUsageLimitsReq, UsageLimitSnapshot, UsageLimitsRes, UsageRecord,
};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void, decode, encode, now_ms};
use crate::manifest::{
    ID, REFRESH_LIMITS_TOPIC, SURFACE_ID, UI_SHELL_SERVICE, VIEW_ID, VIEW_PRIORITY, VIEW_SLOT,
};
use crate::math;
use crate::render::{self, UsageRenderData};
use crate::store::{self, CachedLimits, UsagePeriod, UsageTab, UsageViewState};
use crate::updates::{RecordUpdates, emit_slot_updated, emit_usage_updated};

const LIMITS_AUTO_REFRESH_TTL_MS: u64 = 5 * 60 * 1_000;
const DEFER_REFRESH_DELAY_MS: u64 = 0;

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    let view = json!({
        "id": VIEW_ID,
        "plugin_id": ID,
        "title": "Usage",
        "icon": "bar-chart-2",
        "slot": VIEW_SLOT,
        "order": VIEW_PRIORITY
    });
    let _ = call_void(host, UI_SHELL_SERVICE, "register_view", &view).await;
    let slot = json!({
        "id": SURFACE_ID,
        "plugin_id": ID,
        "service": services::USAGE,
        "slot": VIEW_SLOT,
        "priority": VIEW_PRIORITY,
        "scoped_invalidation": true
    });
    let _ = call_void(host, UI_SHELL_SERVICE, "register_slot_provider", &slot).await;
    crate::shortcuts::register(host).await;
    Ok(())
}

pub(crate) async fn unmount<H: Host>(host: &H) -> Result<(), HostError> {
    let _ = call_void(
        host,
        services::TIMER,
        "cancel_owner",
        &CancelOwnerTimersReq {
            owner_plugin_id: ID.to_owned(),
        },
    )
    .await;
    for service in [UI_SHELL_SERVICE, services::UI] {
        let _ = call_void(host, service, "unregister_plugin", &json!({ "plugin_id": ID })).await;
    }
    Ok(())
}

pub(crate) async fn on_event<H: Host>(
    host: &H,
    updates: &RecordUpdates,
    topic: &str,
    data: Value,
) -> Result<(), HostError> {
    if topic == topics::USAGE_RECORDED {
        if let Ok(record) = serde_json::from_value::<UsageRecord>(data) {
            updates.recorded(host, record).await?;
        }
        return Ok(());
    }
    if topic == REFRESH_LIMITS_TOPIC {
        let req = ReadUsageLimitsReq {
            harness_id: data
                .get("harness_id")
                .and_then(Value::as_str)
                .map(str::to_owned),
            force: data
                .get("force")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        };
        let silent = data.get("auto").and_then(Value::as_bool).unwrap_or(true);
        if perform_refresh_limits(host, &req, silent).await.is_err() {
            finish_refresh_error(host, silent).await?;
        }
        return Ok(());
    }
    if topic == topics::USAGE_UPDATED
        && data.get("origin").and_then(Value::as_str) != Some(ID)
    {
        if data["replayed"] == true && data["session_id"].is_string() {
            updates.invalidate(host).await;
        } else {
            emit_slot_updated(host).await;
        }
    }
    Ok(())
}

pub(crate) async fn dispatch<H: Host>(
    host: &H,
    updates: &RecordUpdates,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if service != services::USAGE {
        return Err(HostError::new(
            "unknown_service",
            format!("unhandled service {service}.{method}"),
        ));
    }
    match method {
        "render_ui" => render_ui(host).await,
        "ui_action" => ui_action(host, decode(input)?).await,
        "refresh_limits" => refresh_limits_rpc(host, input).await,
        "get_limits" => {
            let cached = store::load_limits(host).await;
            encode(&UsageLimitsRes {
                snapshots: cached.snapshots,
            })
        }
        "record_usage" => {
            updates.recorded(host, decode(input)?).await?;
            Ok(json!({ "ok": true }))
        }
        "get_summary" => get_summary_rpc(host).await,
        _ => Err(HostError::new(
            "unknown_method",
            format!("unhandled method {service}.{method}"),
        )),
    }
}

async fn render_ui<H: Host>(host: &H) -> Result<Value, HostError> {
    let mut state = store::load_state(host).await;
    let cached_limits = store::load_limits(host).await;
    let now = now_ms();
    maybe_schedule_open_limits_refresh(host, &mut state, &cached_limits, now).await;
    let (provider_labels, env_options, summary) = if state.tab == UsageTab::Limits {
        (
            snapshot_provider_labels(&cached_limits.snapshots),
            collect_env_options(&[], &cached_limits.snapshots),
            math::UsageSummary::default(),
        )
    } else {
        let records = store::load_records(host).await;
        let labels = load_provider_labels(host, &records, &cached_limits.snapshots).await;
        let envs = collect_env_options(&records, &cached_limits.snapshots);
        let filtered_records = filter_records(&records, &state);
        let pricing_map = load_pricing_map(host, &filtered_records).await;
        let summary = math::aggregate_records(
            &filtered_records,
            state.period,
            now,
            &pricing_map,
            &labels,
        );
        (labels, envs, summary)
    };
    let mut filtered_snapshots = cached_limits.snapshots;
    filtered_snapshots.retain(|s| {
        state.env_filter.as_ref().is_none_or(|env| s.host_id == *env)
            && state.provider_filter.as_ref().is_none_or(|p| s.source_id == *p)
    });
    let root = render::render_page(&UsageRenderData {
        state: &state,
        snapshots: &filtered_snapshots,
        summary: &summary,
        env_options: &env_options,
        provider_options: &provider_labels,
        now_ms: now,
    });
    let surface = UiSurface {
        id: SURFACE_ID.to_owned(),
        plugin_id: ID.to_owned(),
        service: services::USAGE.to_owned(),
        priority: VIEW_PRIORITY,
        root,
    };
    encode(&surface)
}

async fn get_summary_rpc<H: Host>(host: &H) -> Result<Value, HostError> {
    let state = store::load_state(host).await;
    let records = store::load_records(host).await;
    let cached_limits = store::load_limits(host).await;
    let provider_labels = load_provider_labels(host, &records, &cached_limits.snapshots).await;
    let filtered = filter_records(&records, &state);
    let pricing_map = load_pricing_map(host, &filtered).await;
    let summary = math::aggregate_records(
        &filtered,
        state.period,
        now_ms(),
        &pricing_map,
        &provider_labels,
    );
    Ok(json!({
        "total_cost_usd": (summary.total.priced_calls > 0).then_some(summary.total.cost_usd),
        "priced_call_count": summary.total.priced_calls,
        "call_count": summary.total.calls,
        "cache_savings_usd": summary.cache_savings_usd,
        "total_tokens": summary.total.tokens,
        "input_tokens": summary.input_tokens,
        "cached_tokens": summary.cached_tokens,
        "cache_write_tokens": summary.cache_write_tokens,
        "output_tokens": summary.output_tokens,
        "reasoning_tokens": summary.reasoning_tokens,
        "session_count": summary.session_count,
        "turn_count": summary.turn_count,
    }))
}

async fn ui_action<H: Host>(host: &H, req: UiActionReq) -> Result<Value, HostError> {
    let res = match req.action_id.as_str() {
        "cycle" => {
            if crate::shortcuts::cycle(host, &req.payload).await? {
                emit_slot_updated(host).await;
            }
            ok_res(Value::Null)
        }
        "set_tab" => action_set_tab(host, &req.payload).await?,
        "set_breakdown" => action_set_breakdown(host, &req.payload).await?,
        "set_period" => action_set_period(host, &req.payload).await?,
        "set_env" => action_set_env(host, &req.payload).await?,
        "set_provider" => action_set_provider(host, &req.payload).await?,
        "refresh" => action_refresh(host, &req.payload).await?,
        other => UiActionRes {
            ok: false,
            message: Some(format!("unsupported usage action: {other}")),
            data: Value::Null,
        },
    };
    encode(&res)
}

async fn action_set_breakdown<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Ok(breakdown) = serde_json::from_value(payload["breakdown"].clone()) else {
        return Ok(err_res("invalid breakdown"));
    };
    let mut state = store::load_state(host).await;
    state.breakdown = breakdown;
    store::save_state(host, &state).await?;
    emit_slot_updated(host).await;
    Ok(ok_res(json!({ "breakdown": breakdown })))
}

async fn action_set_tab<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(tab) = payload
        .get("tab")
        .and_then(Value::as_str)
        .and_then(UsageTab::parse)
    else {
        return Ok(err_res("invalid tab"));
    };
    let mut state = store::load_state(host).await;
    state.tab = tab;
    store::save_state(host, &state).await?;
    emit_slot_updated(host).await;
    Ok(ok_res(json!({ "tab": tab })))
}

async fn action_set_period<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(period) = payload
        .get("period")
        .and_then(Value::as_str)
        .and_then(UsagePeriod::parse)
    else {
        return Ok(err_res("invalid period"));
    };
    let mut state = store::load_state(host).await;
    state.period = period;
    store::save_state(host, &state).await?;
    emit_slot_updated(host).await;
    Ok(ok_res(json!({ "period": period.as_str() })))
}

async fn action_set_env<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let env = payload
        .get("env")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let mut state = store::load_state(host).await;
    state.env_filter = env;
    store::save_state(host, &state).await?;
    emit_slot_updated(host).await;
    Ok(ok_res(Value::Null))
}

async fn action_set_provider<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let provider = payload
        .get("provider")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let mut state = store::load_state(host).await;
    state.provider_filter = provider;
    store::save_state(host, &state).await?;
    emit_slot_updated(host).await;
    Ok(ok_res(Value::Null))
}

fn is_limits_stale(cached: &CachedLimits, now: u64) -> bool {
    cached.checked_at_ms == 0
        || now.saturating_sub(cached.checked_at_ms) >= LIMITS_AUTO_REFRESH_TTL_MS
}

fn auto_refresh_due(state: &UsageViewState, cached: &CachedLimits, now: u64) -> bool {
    if !is_limits_stale(cached, now) || state.is_refreshing(now) {
        return false;
    }
    state
        .auto_refreshed_at_ms
        .is_none_or(|last| now.saturating_sub(last) >= LIMITS_AUTO_REFRESH_TTL_MS)
}

async fn schedule_limits_refresh_timer<H: Host>(
    host: &H,
    harness_id: Option<&str>,
    force: bool,
    auto: bool,
) -> bool {
    let req = ScheduleTimerReq {
        timer_id: Some(if auto {
            REFRESH_LIMITS_TOPIC.to_owned()
        } else {
            format!("{REFRESH_LIMITS_TOPIC}.manual")
        }),
        delay_ms: DEFER_REFRESH_DELAY_MS,
        topic: REFRESH_LIMITS_TOPIC.to_owned(),
        payload: json!({
            "harness_id": harness_id,
            "force": force,
            "auto": auto,
        }),
        owner_plugin_id: ID.to_owned(),
    };
    call_void(host, services::TIMER, "schedule", &req)
        .await
        .is_ok()
}

async fn maybe_schedule_open_limits_refresh<H: Host>(
    host: &H,
    state: &mut UsageViewState,
    cached: &CachedLimits,
    now: u64,
) {
    if !auto_refresh_due(state, cached, now) {
        return;
    }
    let previous = state.clone();
    state.auto_refreshed_at_ms = Some(now);
    state.refreshing_since_ms = Some(now);
    if store::save_state(host, state).await.is_err() {
        *state = previous;
    } else if !schedule_limits_refresh_timer(host, None, true, true).await {
        *state = previous;
        let _ = store::save_state(host, state).await;
    }
}

fn is_deferred_refresh(input: &Value) -> bool {
    input.get("defer") == Some(&Value::Bool(true))
        || input.get("background") == Some(&Value::Bool(true))
}

async fn action_refresh<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let req = ReadUsageLimitsReq {
        harness_id: payload
            .get("harness_id")
            .and_then(Value::as_str)
            .map(str::to_owned),
        force: payload
            .get("force")
            .and_then(Value::as_bool)
            .unwrap_or(true),
    };
    if is_deferred_refresh(payload) && req.harness_id.is_none() {
        let mut state = store::load_state(host).await;
        let now = now_ms();
        if state.is_refreshing(now) {
            return Ok(ok_res(json!({ "refreshing": true })));
        }
        state.refreshing_since_ms = Some(now);
        state.auto_refreshed_at_ms = Some(now);
        state.status_message = None;
        state.status_is_error = false;
        store::save_state(host, &state).await?;
        if schedule_limits_refresh_timer(host, None, req.force, false).await {
            emit_slot_updated(host).await;
            return Ok(ok_res(json!({ "refreshing": true })));
        }
    }
    let res = perform_refresh_limits(host, &req, false).await?;
    Ok(ok_res(json!({ "snapshots": res.snapshots.len() })))
}

async fn refresh_limits_rpc<H: Host>(host: &H, input: Value) -> Result<Value, HostError> {
    let deferred = is_deferred_refresh(&input);
    let req: ReadUsageLimitsReq = if input.is_null() {
        ReadUsageLimitsReq::default()
    } else {
        decode(input)?
    };
    if deferred {
        let _ = schedule_limits_refresh_timer(host, req.harness_id.as_deref(), req.force, true)
            .await;
        let cached = store::load_limits(host).await;
        return encode(&UsageLimitsRes {
            snapshots: cached.snapshots,
        });
    }
    let res = perform_refresh_limits(host, &req, false).await?;
    encode(&res)
}

async fn perform_refresh_limits<H: Host>(
    host: &H,
    req: &ReadUsageLimitsReq,
    silent_on_error: bool,
) -> Result<UsageLimitsRes, HostError> {
    let checked = now_ms();
    match fetch_limit_snapshots(host, req).await {
        Ok(incoming) => {
            let snapshots = if req.harness_id.as_deref().is_some_and(|id| !id.trim().is_empty()) {
                let existing = store::load_limits(host).await.snapshots;
                merge_refreshed_snapshots(existing, req.harness_id.as_deref(), &incoming)
            } else {
                incoming.clone()
            };
            store::save_limits(
                host,
                &CachedLimits {
                    snapshots,
                    checked_at_ms: checked,
                },
            )
            .await?;
            let mut state = store::load_state(host).await;
            state.refreshed_at_ms = Some(checked);
            state.auto_refreshed_at_ms = Some(checked);
            state.refreshing_since_ms = None;
            state.status_message = None;
            state.status_is_error = false;
            store::save_state(host, &state).await?;
            emit_slot_updated(host).await;
            emit_usage_updated(host).await;
            Ok(UsageLimitsRes {
                snapshots: incoming,
            })
        }
        Err(()) => finish_refresh_error(host, silent_on_error).await,
    }
}

async fn finish_refresh_error<H: Host>(
    host: &H,
    silent_on_error: bool,
) -> Result<UsageLimitsRes, HostError> {
    let cached = store::load_limits(host).await;
    let mut state = store::load_state(host).await;
    let was_refreshing = state.refreshing_since_ms.take().is_some();
    if !silent_on_error {
        let message = if cached.snapshots.is_empty() {
            "Could not refresh limits. No cached limits are available."
        } else {
            "Could not refresh limits. Showing the last available data."
        };
        state.status_message = Some(message.to_owned());
        state.status_is_error = true;
    }
    if was_refreshing || !silent_on_error {
        store::save_state(host, &state).await?;
        emit_slot_updated(host).await;
    }
    Ok(UsageLimitsRes {
        snapshots: cached.snapshots,
    })
}

async fn discover_limit_providers<H: Host>(host: &H) -> Vec<String> {
    let Ok(status) = host
        .call(services::KERNEL_CONTROL, "status", Value::Null)
        .await
    else {
        return vec![services::ACP_REMOTE.to_owned()];
    };
    let Some(active) = status["active_services"].as_array() else {
        return vec![services::ACP_REMOTE.to_owned()];
    };
    let mut providers = BTreeSet::new();
    let mut has_acp_remote = false;
    let mut has_acp_usage_service = false;
    for name in active.iter().filter_map(Value::as_str) {
        if name.starts_with(services::USAGE_LIMITS_PREFIX) {
            if name == "service.usage_limits.acp_remote" {
                has_acp_usage_service = true;
            }
            providers.insert(name.to_owned());
        } else if name == services::ACP_REMOTE {
            has_acp_remote = true;
        }
    }
    if has_acp_remote && !has_acp_usage_service {
        providers.insert(services::ACP_REMOTE.to_owned());
    }
    providers.into_iter().collect()
}

async fn fetch_limit_snapshots<H: Host>(
    host: &H,
    req: &ReadUsageLimitsReq,
) -> Result<Vec<UsageLimitSnapshot>, ()> {
    let providers = discover_limit_providers(host).await;
    if providers.is_empty() {
        return Ok(Vec::new());
    }
    let outcomes = if providers.len() > 1 {
        match fetch_limit_providers_parallel(host, &providers, req).await {
            Some(results) => results,
            None => fetch_limit_providers_joined(host, &providers, req).await,
        }
    } else {
        fetch_limit_providers_joined(host, &providers, req).await
    };
    collect_limit_outcomes(outcomes)
}

async fn fetch_limit_providers_parallel<H: Host>(
    host: &H,
    providers: &[String],
    req: &ReadUsageLimitsReq,
) -> Option<Vec<Result<UsageLimitsRes, ()>>> {
    let input = encode(req).ok()?;
    let calls: Vec<ParallelCall> = providers
        .iter()
        .map(|service| ParallelCall {
            service: service.clone(),
            method: READ_USAGE_LIMITS_METHOD.to_owned(),
            input: input.clone(),
        })
        .collect();
    let results: Vec<Result<Value, String>> =
        call_json(host, services::KERNEL_CONTROL, "call_parallel", &calls)
            .await
            .ok()?;
    Some(
        results
            .into_iter()
            .map(|entry| entry.ok().and_then(|v| decode::<UsageLimitsRes>(v).ok()).ok_or(()))
            .collect(),
    )
}

async fn fetch_limit_providers_joined<H: Host>(
    host: &H,
    providers: &[String],
    req: &ReadUsageLimitsReq,
) -> Vec<Result<UsageLimitsRes, ()>> {
    let calls = providers
        .iter()
        .map(|service| call_json::<_, _, UsageLimitsRes>(host, service, READ_USAGE_LIMITS_METHOD, req))
        .collect();
    crate::host::join_all(calls)
        .await
        .into_iter()
        .map(|res| res.map_err(|_| ()))
        .collect()
}

fn collect_limit_outcomes(
    outcomes: Vec<Result<UsageLimitsRes, ()>>,
) -> Result<Vec<UsageLimitSnapshot>, ()> {
    let mut snapshots = Vec::new();
    let mut succeeded = 0usize;
    let mut failed = 0usize;
    for outcome in outcomes {
        match outcome {
            Ok(res) => {
                succeeded += 1;
                append_unique_snapshots(&mut snapshots, res.snapshots);
            }
            Err(()) => {
                failed += 1;
            }
        }
    }
    if succeeded == 0 && failed > 0 {
        return Err(());
    }
    Ok(snapshots)
}

fn append_unique_snapshots(
    target: &mut Vec<UsageLimitSnapshot>,
    incoming: Vec<UsageLimitSnapshot>,
) {
    for snap in incoming {
        if let Some(pos) = target
            .iter()
            .position(|existing| {
                existing.source_id == snap.source_id && existing.host_id == snap.host_id
            })
        {
            if !snap.windows.is_empty() || target[pos].windows.is_empty() {
                target[pos] = snap;
            }
        } else {
            target.push(snap);
        }
    }
}

fn matches_harness_source(source_id: &str, harness_id: &str) -> bool {
    source_id == harness_id || source_id.strip_prefix("acp_") == Some(harness_id)
}

fn merge_refreshed_snapshots(
    existing: Vec<UsageLimitSnapshot>,
    harness_id: Option<&str>,
    incoming: &[UsageLimitSnapshot],
) -> Vec<UsageLimitSnapshot> {
    let Some(target) = harness_id.map(str::trim).filter(|id| !id.is_empty()) else {
        return incoming.to_vec();
    };
    if incoming.is_empty() {
        return existing
            .into_iter()
            .filter(|snap| !matches_harness_source(&snap.source_id, target))
            .collect();
    }
    let mut merged = existing;
    for snap in incoming {
        if let Some(pos) = merged
            .iter()
            .position(|s| s.source_id == snap.source_id && s.host_id == snap.host_id)
        {
            merged[pos] = snap.clone();
        } else {
            merged.push(snap.clone());
        }
    }
    merged
}

fn snapshot_provider_labels(snapshots: &[UsageLimitSnapshot]) -> BTreeMap<String, String> {
    let mut labels = BTreeMap::new();
    for snap in snapshots {
        labels
            .entry(snap.source_id.clone())
            .or_insert_with(|| snap.source_label.clone());
    }
    labels
}

async fn load_provider_labels<H: Host>(
    host: &H,
    records: &[UsageRecord],
    snapshots: &[UsageLimitSnapshot],
) -> BTreeMap<String, String> {
    let mut labels = BTreeMap::new();
    if let Ok(list) =
        call_json::<_, _, ProviderStateRes>(host, services::PROVIDERS, "get_state", &Value::Null)
            .await
    {
        for provider in list.providers {
            labels.insert(provider.id, provider.label);
        }
    }
    for snap in snapshots {
        labels
            .entry(snap.source_id.clone())
            .or_insert_with(|| snap.source_label.clone());
    }
    for rec in records {
        if let Some(lbl) = rec.provider_label.as_deref().filter(|s| !s.trim().is_empty()) {
            labels
                .entry(rec.provider_id.clone())
                .or_insert_with(|| lbl.to_owned());
        } else {
            labels
                .entry(rec.provider_id.clone())
                .or_insert_with(|| rec.provider_id.clone());
        }
    }
    labels
}

async fn load_pricing_map<H: Host>(
    host: &H,
    records: &[UsageRecord],
) -> BTreeMap<(String, String), ModelPricing> {
    let mut unique = BTreeSet::new();
    for rec in records {
        if !rec.model.trim().is_empty() {
            unique.insert((rec.provider_id.clone(), rec.model.clone()));
        }
    }
    if unique.is_empty() {
        return BTreeMap::new();
    }
    let keys: Vec<(String, String)> = unique.into_iter().collect();
    let queries = keys
        .iter()
        .map(|(provider_id, model)| CatalogLookupReq {
            provider_id: provider_id
                .strip_prefix("acp_")
                .unwrap_or(provider_id)
                .to_owned(),
            model: model.clone(),
            base_url: None,
        })
        .collect();
    let req = CatalogLookupBatchReq { queries };
    match call_json::<_, _, CatalogLookupBatchRes>(
        host,
        services::MODEL_CATALOG,
        "lookup_batch",
        &req,
    )
    .await
    {
        Ok(res) => collect_batch_pricing(keys, res),
        Err(err) if is_unsupported_method(&err) => load_pricing_map_single(host, &keys).await,
        Err(_) => BTreeMap::new(),
    }
}

fn collect_batch_pricing(
    keys: Vec<(String, String)>,
    res: CatalogLookupBatchRes,
) -> BTreeMap<(String, String), ModelPricing> {
    let mut out = BTreeMap::new();
    for ((provider_id, model), item) in keys.into_iter().zip(res.items) {
        if let Some(pricing) = item.capabilities.and_then(|c| c.pricing) {
            out.insert((provider_id, model), pricing);
        }
    }
    out
}

async fn load_pricing_map_single<H: Host>(
    host: &H,
    keys: &[(String, String)],
) -> BTreeMap<(String, String), ModelPricing> {
    let mut out = BTreeMap::new();
    for (provider_id, model) in keys {
        let lookup_provider = provider_id.strip_prefix("acp_").unwrap_or(provider_id);
        let req = CatalogLookupReq {
            provider_id: lookup_provider.to_owned(),
            model: model.clone(),
            base_url: None,
        };
        if let Ok(res) =
            call_json::<_, _, CatalogLookupRes>(host, services::MODEL_CATALOG, "lookup", &req).await
            && let Some(pricing) = res.capabilities.and_then(|c| c.pricing)
        {
            out.insert((provider_id.clone(), model.clone()), pricing);
        }
    }
    out
}

fn is_unsupported_method(error: &HostError) -> bool {
    matches!(
        error.code.as_str(),
        "unknown_method" | "unimplemented" | "unsupported" | "not_supported"
    ) || error.message.contains("unknown_method")
        || error.message.contains("unsupported call")
        || error.message.contains("unsupported method")
}

fn collect_env_options(records: &[UsageRecord], snapshots: &[UsageLimitSnapshot]) -> Vec<String> {
    let mut set = BTreeSet::new();
    for rec in records {
        if !rec.host_id.trim().is_empty() {
            set.insert(rec.host_id.clone());
        }
    }
    for snap in snapshots {
        if !snap.host_id.trim().is_empty() {
            set.insert(snap.host_id.clone());
        }
    }
    set.into_iter().collect()
}

fn filter_records(records: &[UsageRecord], state: &UsageViewState) -> Vec<UsageRecord> {
    records
        .iter()
        .filter(|r| {
            state
                .env_filter
                .as_deref()
                .is_none_or(|env| r.host_id == env)
        })
        .filter(|r| {
            state
                .provider_filter
                .as_deref()
                .is_none_or(|p| r.provider_id == p)
        })
        .cloned()
        .collect()
}

fn ok_res(data: Value) -> UiActionRes {
    UiActionRes {
        ok: true,
        message: None,
        data,
    }
}

fn err_res(msg: &str) -> UiActionRes {
    UiActionRes {
        ok: false,
        message: Some(msg.to_owned()),
        data: Value::Null,
    }
}
