use std::collections::{BTreeMap, BTreeSet};

use nacho_contracts::model_catalog::{CatalogLookupReq, CatalogLookupRes, ModelPricing};
use nacho_contracts::providers::ProviderStateRes;
use nacho_contracts::services;
use nacho_contracts::topics;
use nacho_contracts::ui::{UiActionReq, UiActionRes, UiSlotUpdatedEvent, UiSurface};
use nacho_contracts::usage::{
    READ_USAGE_LIMITS_METHOD, ReadUsageLimitsReq, UsageLimitSnapshot, UsageLimitsRes, UsageRecord,
};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void, decode, encode, now_ms};
use crate::manifest::{
    ID, SURFACE_ID, UI_SHELL_SERVICE, VIEW_ID, VIEW_PRIORITY, VIEW_SLOT,
};
use crate::math;
use crate::render::{self, UsageRenderData};
use crate::store::{self, CachedLimits, UsagePeriod, UsageTab, UsageViewState};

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
    for service in [UI_SHELL_SERVICE, services::UI] {
        let _ = call_void(host, service, "unregister_plugin", &json!({ "plugin_id": ID })).await;
    }
    Ok(())
}

pub(crate) async fn on_event<H: Host>(
    host: &H,
    topic: &str,
    data: Value,
) -> Result<(), HostError> {
    if topic == topics::USAGE_RECORDED {
        if let Ok(record) = serde_json::from_value::<UsageRecord>(data) {
            store::append_record(host, record).await?;
            notify_usage_view(host).await;
        }
        return Ok(());
    }
    if topic == topics::USAGE_UPDATED
        && data.get("origin").and_then(Value::as_str) != Some(ID)
    {
        emit_slot_updated(host).await;
    }
    Ok(())
}

pub(crate) async fn dispatch<H: Host>(
    host: &H,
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
            let rec: UsageRecord = decode(input)?;
            store::append_record(host, rec).await?;
            notify_usage_view(host).await;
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
    let state = store::load_state(host).await;
    let cached_limits = store::load_limits(host).await;
    let records = store::load_records(host).await;
    let now = now_ms();
    let provider_labels = load_provider_labels(host, &records, &cached_limits.snapshots).await;
    let env_options = collect_env_options(&records, &cached_limits.snapshots);
    let filtered_snapshots = filter_snapshots(&cached_limits.snapshots, &state);
    let summary = if state.tab == UsageTab::Limits {
        math::UsageSummary::default()
    } else {
        let filtered_records = filter_records(&records, &state);
        let pricing_map = load_pricing_map(host, &filtered_records).await;
        math::aggregate_records(
            &filtered_records,
            state.period,
            now,
            &pricing_map,
            &provider_labels,
        )
    };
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
    let res = perform_refresh_limits(host, &req).await?;
    Ok(ok_res(json!({ "snapshots": res.snapshots.len() })))
}

async fn refresh_limits_rpc<H: Host>(host: &H, input: Value) -> Result<Value, HostError> {
    let req: ReadUsageLimitsReq = if input.is_null() {
        ReadUsageLimitsReq {
            harness_id: None,
            force: true,
        }
    } else {
        decode(input)?
    };
    let res = perform_refresh_limits(host, &req).await?;
    encode(&res)
}

async fn perform_refresh_limits<H: Host>(
    host: &H,
    req: &ReadUsageLimitsReq,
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
            state.status_message = None;
            state.status_is_error = false;
            store::save_state(host, &state).await?;
            notify_usage_view(host).await;
            Ok(UsageLimitsRes {
                snapshots: incoming,
            })
        }
        Err(()) => {
            let mut state = store::load_state(host).await;
            let cached = store::load_limits(host).await;
            let message = if cached.snapshots.is_empty() {
                "Could not refresh limits. No cached limits are available."
            } else {
                "Could not refresh limits. Showing the last available data."
            };
            state.status_message = Some(message.to_owned());
            state.status_is_error = true;
            store::save_state(host, &state).await?;
            emit_slot_updated(host).await;
            Ok(UsageLimitsRes {
                snapshots: cached.snapshots,
            })
        }
    }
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
    let mut snapshots = Vec::new();
    let mut succeeded = 0usize;
    let mut failed = 0usize;
    for service in providers {
        match call_json::<_, _, UsageLimitsRes>(host, &service, READ_USAGE_LIMITS_METHOD, req).await
        {
            Ok(res) => {
                succeeded += 1;
                append_unique_snapshots(&mut snapshots, res.snapshots);
            }
            Err(_) => {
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
    let mut keys = BTreeSet::new();
    for rec in records {
        if !rec.model.trim().is_empty() {
            keys.insert((rec.provider_id.clone(), rec.model.clone()));
        }
    }
    let mut out = BTreeMap::new();
    for (provider_id, model) in keys {
        let lookup_provider = provider_id.strip_prefix("acp_").unwrap_or(&provider_id);
        let req = CatalogLookupReq {
            provider_id: lookup_provider.to_owned(),
            model: model.clone(),
            base_url: None,
        };
        if let Ok(res) =
            call_json::<_, _, CatalogLookupRes>(host, services::MODEL_CATALOG, "lookup", &req).await
            && let Some(pricing) = res.capabilities.and_then(|c| c.pricing)
        {
            out.insert((provider_id, model), pricing);
        }
    }
    out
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

fn filter_snapshots(
    snapshots: &[UsageLimitSnapshot],
    state: &UsageViewState,
) -> Vec<UsageLimitSnapshot> {
    snapshots
        .iter()
        .filter(|s| {
            state
                .env_filter
                .as_deref()
                .is_none_or(|env| s.host_id == env)
        })
        .filter(|s| {
            state
                .provider_filter
                .as_deref()
                .is_none_or(|p| s.source_id == p)
        })
        .cloned()
        .collect()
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

async fn notify_usage_view<H: Host>(host: &H) {
    emit_slot_updated(host).await;
    let _ = host
        .emit(topics::USAGE_UPDATED, json!({ "origin": ID }))
        .await;
}

async fn emit_slot_updated<H: Host>(host: &H) {
    let event = UiSlotUpdatedEvent {
        plugin_id: Some(ID.to_owned()),
        surface_id: Some("nacho.ui.shell.window-root".to_owned()),
        slot_id: Some(VIEW_SLOT.to_owned()),
        session_id: None,
        kind: Some("usage_updated".to_owned()),
    };
    if let Ok(payload) = serde_json::to_value(&event) {
        let _ = host.emit(topics::UI_SLOT_UPDATED, payload).await;
    }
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
