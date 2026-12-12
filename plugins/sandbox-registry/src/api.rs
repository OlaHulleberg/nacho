use std::collections::{BTreeMap, BTreeSet};

use nacho_contracts::runtime::ComputeStatus;
use nacho_contracts::sandbox::{
    ListSandboxesRes, LoadBalanceStrategy, ProbeSandboxUsageReq, ProbeSandboxUsageRes,
    RecordSandboxUsageReq, RegisterSandboxReq, ResetSandboxUsageReq, SandboxBudgetPolicy,
    SandboxExecReq, SandboxExecRes, SandboxPoolConfig, SandboxPoolSyncPayload, SandboxProbeRes,
    SandboxProvider, SandboxProviderView, SandboxSessionReq, SandboxUsageSnapshot,
    SelectSandboxReq, SelectSandboxRes, SetSandboxBudgetReq, SetSandboxStrategyReq,
    UnregisterSandboxReq,
};
use nacho_contracts::services;
use nacho_contracts::topics;
use nacho_contracts::ui::{UiActionReq, UiActionRes, UiSurface};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::budget::{self, SelectionInput};
use crate::clock;
use crate::host::{Host, HostError, call_json, call_void, decode, encode};
use crate::manifest::{
    ID, NAMESPACE, POOL_CONFIG_KEY, PROVIDERS_KEY, RR_COUNTER_KEY, SESSIONS_NAMESPACE,
    SETTINGS_SECTION_ID, SETTINGS_SLOT, UI_SERVICE, UI_SHELL_SERVICE, USAGE_NAMESPACE,
};
use crate::store;
use crate::ui;

const MAX_FAILOVER_ATTEMPTS: usize = 4;

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    let section = json!({
        "id": SETTINGS_SECTION_ID,
        "plugin_id": ID,
        "label": "Sandboxes",
        "icon": "server",
        "slot": SETTINGS_SLOT,
        "order": 35
    });
    let _ = call_void(host, UI_SHELL_SERVICE, "register_settings_section", &section).await;
    let slot_provider = json!({
        "id": "nacho.sandbox-registry.settings",
        "plugin_id": ID,
        "service": UI_SERVICE,
        "slot": SETTINGS_SLOT,
        "priority": 100,
        "scoped_invalidation": true
    });
    let _ = call_void(host, UI_SHELL_SERVICE, "register_slot_provider", &slot_provider).await;
    Ok(())
}

#[cfg(feature = "native")]
pub(crate) async fn unmount<H: Host>(host: &H) -> Result<(), HostError> {
    let req = json!({ "plugin_id": ID });
    let _ = call_void(host, UI_SHELL_SERVICE, "unregister_plugin", &req).await;
    Ok(())
}

pub(crate) async fn dispatch<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if matches!(
        method,
        "list"
            | "render_ui"
            | "ui_action"
            | "set_strategy"
            | "set_budget"
            | "reset_usage"
            | "probe_usage"
            | "import_sync"
            | "export_sync"
    ) && cloud_selected(host).await?
    {
        if matches!(method, "export_sync" | "import_sync") {
            let allowed = host
                .call(
                    services::RUNTIMES,
                    "pool_operation",
                    json!({"method":"legacy_sync_allowed"}),
                )
                .await?;
            if allowed == true {
                return dispatch_local(host, service, method, input).await;
            }
            return Err(HostError::new(
                "pool_managed",
                "Configuration sync is disabled for this deployment",
            ));
        }
        let request = json!({"service":service,"method":method,"input":input});
        let result = host
            .call(services::RUNTIMES, "pool_operation", request)
            .await?;
        if !matches!(method, "render_ui" | "list") {
            emit_updated(host).await?;
        }
        return Ok(result);
    }
    dispatch_local(host, service, method, input).await
}

async fn dispatch_local<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if service == UI_SERVICE {
        return dispatch_ui(host, method, input).await;
    }
    if service != services::SANDBOXES {
        return Err(unknown(service, method));
    }
    match method {
        "register" => register(host, decode(input)?).await,
        "unregister" => unregister(host, decode(input)?).await,
        "list" => list(host, input.get("now_ms").and_then(Value::as_u64)).await,
        "set_strategy" => set_strategy(host, decode(input)?).await,
        "set_budget" => set_budget(host, decode(input)?).await,
        "reset_usage" => reset_usage(host, decode(input)?).await,
        "record_usage" => record_usage(host, decode(input)?).await,
        "preview_usage" => encode(&preview_usage(host, &decode(input)?).await?),
        _ => dispatch_execution(host, method, input).await,
    }
}

async fn dispatch_execution<H: Host>(
    host: &H,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    match method {
        "select" => select(host, decode(input)?).await,
        "exec" => exec(host, decode(input)?).await,
        "compute_status" => compute_status(host, decode(input)?).await,
        "sleep_compute" => sleep_compute(host, decode(input)?).await,
        "remote_changes" => remote_changes(host, decode(input)?).await,
        "probe_usage" => probe_usage(host, decode(input)?).await,
        "export_sync" => export_sync(host).await,
        "import_sync" => import_sync(host, decode(input)?).await,
        _ => Err(unknown(services::SANDBOXES, method)),
    }
}

async fn dispatch_ui<H: Host>(
    host: &H,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    match method {
        "render_ui" => render_ui(host).await,
        "ui_action" => ui_action(host, decode(input)?).await,
        _ => Err(unknown(UI_SERVICE, method)),
    }
}

async fn render_ui<H: Host>(host: &H) -> Result<Value, HostError> {
    let snapshot = build_snapshot(host, None).await?;
    let surface = UiSurface {
        id: "nacho.sandbox-registry.settings".to_owned(),
        plugin_id: ID.to_owned(),
        service: UI_SERVICE.to_owned(),
        priority: 100,
        root: ui::render_settings_page(&snapshot),
    };
    encode(&surface)
}

async fn ui_action<H: Host>(host: &H, req: UiActionReq) -> Result<Value, HostError> {
    let res = match req.action_id.as_str() {
        "set_strategy" => action_set_strategy(host, &req.payload).await,
        "toggle_enabled" => action_toggle_enabled(host, &req.payload).await,
        "toggle_overage" => action_toggle_overage(host, &req.payload).await,
        "set_safety_margin" => action_set_safety_margin(host, &req.payload).await,
        "pin_provider" => action_pin_provider(host, &req.payload).await,
        "probe_all" => action_probe(host, None).await,
        "probe_one" => action_probe(host, payload_str(&req.payload, "provider_id")).await,
        other => Ok(failed(format!("unsupported sandbox action: {other}"))),
    }?;
    encode(&res)
}

async fn action_set_strategy<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let strategy: LoadBalanceStrategy = decode(
        payload
            .get("strategy")
            .cloned()
            .unwrap_or_else(|| json!("headroom_weighted")),
    )?;
    let mut cfg = load_pool_config(host).await?;
    cfg.strategy = strategy;
    store::put(host, NAMESPACE, POOL_CONFIG_KEY, &cfg).await?;
    emit_updated(host).await?;
    Ok(ok_res(Some("Updated sandbox load-balancing strategy".to_owned())))
}

async fn action_pin_provider<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(provider_id) = payload_str(payload, "provider_id") else {
        return Ok(failed("Missing provider_id".to_owned()));
    };
    let mut cfg = load_pool_config(host).await?;
    cfg.strategy = LoadBalanceStrategy::Manual;
    cfg.pinned_provider_id = Some(provider_id.clone());
    store::put(host, NAMESPACE, POOL_CONFIG_KEY, &cfg).await?;
    emit_updated(host).await?;
    Ok(ok_res(Some(format!("Pinned sandbox provider to {provider_id}"))))
}

async fn action_toggle_enabled<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(provider_id) = payload_str(payload, "provider_id") else {
        return Ok(failed("Missing provider_id".to_owned()));
    };
    let enabled = payload
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let mut budget = effective_budget_for(host, &provider_id).await?;
    budget.enabled = enabled;
    save_budget(host, &provider_id, budget).await?;
    Ok(ok_res(None))
}

async fn action_toggle_overage<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(provider_id) = payload_str(payload, "provider_id") else {
        return Ok(failed("Missing provider_id".to_owned()));
    };
    let allow = payload
        .get("allow_overage")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut budget = effective_budget_for(host, &provider_id).await?;
    budget.allow_overage = allow;
    save_budget(host, &provider_id, budget).await?;
    Ok(ok_res(None))
}

async fn action_set_safety_margin<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(provider_id) = payload_str(payload, "provider_id") else {
        return Ok(failed("Missing provider_id".to_owned()));
    };
    let cap = payload
        .get("safety_margin_pct")
        .and_then(Value::as_u64)
        .unwrap_or(90)
        .min(100) as u8;
    let mut budget = effective_budget_for(host, &provider_id).await?;
    budget.safety_margin_pct = cap;
    save_budget(host, &provider_id, budget).await?;
    Ok(ok_res(Some(format!("Safety cap set to {cap}%"))))
}

async fn action_probe<H: Host>(
    host: &H,
    provider_id: Option<String>,
) -> Result<UiActionRes, HostError> {
    let req = ProbeSandboxUsageReq {
        provider_id,
        now_ms: None,
    };
    let res = run_probe_usage(host, req).await?;
    let count = res.checked.len();
    let msg = if res.errors.is_empty() {
        format!("Checked usage for {count} sandbox provider(s)")
    } else {
        format!(
            "Checked {count} provider(s), {} error(s)",
            res.errors.len()
        )
    };
    Ok(UiActionRes {
        ok: res.errors.is_empty() || count > 0,
        message: Some(msg),
        data: encode(&res)?,
    })
}

async fn register<H: Host>(host: &H, req: RegisterSandboxReq) -> Result<Value, HostError> {
    let mut providers = load_providers(host).await?;
    providers.insert(req.provider.id.clone(), req.provider);
    store::put(host, NAMESPACE, PROVIDERS_KEY, &providers).await?;
    emit_updated(host).await?;
    Ok(Value::Null)
}

async fn unregister<H: Host>(host: &H, req: UnregisterSandboxReq) -> Result<Value, HostError> {
    let mut providers = load_providers(host).await?;
    providers.remove(&req.id);
    store::put(host, NAMESPACE, PROVIDERS_KEY, &providers).await?;
    emit_updated(host).await?;
    Ok(Value::Null)
}

async fn list<H: Host>(host: &H, now_ms: Option<u64>) -> Result<Value, HostError> {
    encode(&build_snapshot(host, now_ms).await?)
}

async fn set_strategy<H: Host>(host: &H, req: SetSandboxStrategyReq) -> Result<Value, HostError> {
    let mut cfg = load_pool_config(host).await?;
    cfg.strategy = req.strategy;
    if req.pinned_provider_id.is_some() {
        cfg.pinned_provider_id = req.pinned_provider_id;
    }
    store::put(host, NAMESPACE, POOL_CONFIG_KEY, &cfg).await?;
    emit_updated(host).await?;
    Ok(Value::Null)
}

async fn set_budget<H: Host>(host: &H, req: SetSandboxBudgetReq) -> Result<Value, HostError> {
    save_budget(host, &req.provider_id, req.budget).await?;
    Ok(Value::Null)
}

async fn save_budget<H: Host>(
    host: &H,
    provider_id: &str,
    budget: SandboxBudgetPolicy,
) -> Result<(), HostError> {
    let mut cfg = load_pool_config(host).await?;
    cfg.budgets.insert(provider_id.to_owned(), budget);
    store::put(host, NAMESPACE, POOL_CONFIG_KEY, &cfg).await?;
    emit_updated(host).await
}

async fn reset_usage<H: Host>(host: &H, req: ResetSandboxUsageReq) -> Result<Value, HostError> {
    let period = req
        .period
        .unwrap_or_else(|| clock::period_for_ms(clock::current_now_ms(None)));
    let key = usage_key(&period, &req.provider_id);
    store::delete(host, USAGE_NAMESPACE, &key).await?;
    emit_updated(host).await?;
    Ok(Value::Null)
}

async fn record_usage<H: Host>(host: &H, req: RecordSandboxUsageReq) -> Result<Value, HostError> {
    let usage = preview_usage(host, &req).await?;
    let key = usage_key(&usage.period, &req.provider_id);
    store::put(host, USAGE_NAMESPACE, &key, &usage).await?;
    emit_updated(host).await?;
    encode(&usage)
}

async fn preview_usage<H: Host>(
    host: &H,
    req: &RecordSandboxUsageReq,
) -> Result<SandboxUsageSnapshot, HostError> {
    let now_ms = clock::current_now_ms(req.now_ms);
    let period = req.period.clone().unwrap_or_else(|| clock::period_for_ms(now_ms));
    let providers = filtered_providers(host).await?;
    let provider = providers.get(&req.provider_id);
    let cfg = load_pool_config(host).await?;
    let policy = effective_policy(&cfg, &req.provider_id, provider);
    let rate_card = provider.map(|p| p.rate_card.clone()).unwrap_or_default();
    let mut usage = load_usage(host, &period, &req.provider_id).await?;
    budget::apply_delta(&mut usage, &req.delta, &policy, &rate_card, &period);
    Ok(usage)
}

async fn select<H: Host>(host: &H, req: SelectSandboxReq) -> Result<Value, HostError> {
    let selected = select_internal(host, &req).await?;
    encode(&selected)
}

async fn select_internal<H: Host>(
    host: &H,
    req: &SelectSandboxReq,
) -> Result<SelectSandboxRes, HostError> {
    let snapshot = build_snapshot(host, req.now_ms).await?;
    let sticky: Option<String> = store::get(host, SESSIONS_NAMESPACE, &req.session_id).await?;
    let rr_counter: u64 = store::get(host, NAMESPACE, RR_COUNTER_KEY)
        .await?
        .unwrap_or(0);
    let session_counts = count_sessions(&snapshot.session_assignments);
    let selection = SelectionInput {
        views: &snapshot.providers,
        strategy: snapshot.strategy,
        pinned_id: snapshot.pinned_provider_id.as_deref(),
        rr_counter,
        session_counts: &session_counts,
        sticky_id: sticky.as_deref(),
        exclude: &req.exclude_provider_ids,
    };
    let chosen = budget::select_provider(&selection)
        .cloned()
        .ok_or_else(|| no_eligible_provider_error(&snapshot.providers, &req.exclude_provider_ids))?;
    let changed = sticky.as_deref() != Some(chosen.provider.id.as_str());
    if changed {
        store::put(host, SESSIONS_NAMESPACE, &req.session_id, &chosen.provider.id).await?;
        let next_rr = rr_counter.wrapping_add(1);
        store::put(host, NAMESPACE, RR_COUNTER_KEY, &next_rr).await?;
    }
    Ok(SelectSandboxRes {
        provider: chosen.provider,
        budget: chosen.budget,
        usage: chosen.usage,
    })
}

async fn exec<H: Host>(host: &H, req: SandboxExecReq) -> Result<Value, HostError> {
    let mut excluded = Vec::new();
    let mut last_error = None;
    for _ in 0..MAX_FAILOVER_ATTEMPTS {
        let pick_req = SelectSandboxReq {
            session_id: req.exec.session_id.clone(),
            exclude_provider_ids: excluded.clone(),
            now_ms: req.now_ms,
        };
        let picked = match select_internal(host, &pick_req).await {
            Ok(picked) => picked,
            Err(err) => return Err(last_error.unwrap_or(err)),
        };
        match call_json::<_, _, SandboxExecRes>(host, &picked.provider.service, "exec", &req).await {
            Ok(mut res) => {
                if res.provider_id.is_empty() {
                    res.provider_id = picked.provider.id.clone();
                }
                let usage_req = RecordSandboxUsageReq {
                    provider_id: picked.provider.id.clone(),
                    delta: res.usage.clone(),
                    now_ms: req.now_ms,
                    period: None,
                };
                let _ = record_usage(host, usage_req).await;
                return encode(&res);
            }
            Err(err) if is_failover_error(&err) => {
                excluded.push(picked.provider.id);
                last_error = Some(err);
            }
            Err(err) => return Err(err),
        }
    }
    Err(last_error.unwrap_or_else(|| {
        HostError::new("sandbox_unavailable", "all sandbox providers failed")
    }))
}

fn is_failover_error(err: &HostError) -> bool {
    matches!(
        err.code.as_str(),
        "sandbox_quota_exhausted"
            | "sandbox_rate_limited"
            | "sandbox_unavailable"
            | "sandbox_unconfigured"
            | "service_not_found"
    )
}

async fn compute_status<H: Host>(host: &H, req: SandboxSessionReq) -> Result<Value, HostError> {
    let Some(provider) = assigned_or_first_ready(host, &req.session_id).await? else {
        return encode(&ComputeStatus::default());
    };
    match host
        .call(&provider.service, "status", encode(&req)?)
        .await
    {
        Ok(val) => Ok(val),
        Err(_) => encode(&ComputeStatus::default()),
    }
}

async fn sleep_compute<H: Host>(host: &H, req: SandboxSessionReq) -> Result<Value, HostError> {
    let Some(provider) = assigned_or_first_ready(host, &req.session_id).await? else {
        return encode(&ComputeStatus::default());
    };
    let val = host.call(&provider.service, "sleep", encode(&req)?).await?;
    emit_updated(host).await?;
    Ok(val)
}

async fn remote_changes<H: Host>(host: &H, req: SandboxSessionReq) -> Result<Value, HostError> {
    let Some(provider) = assigned_or_first_ready(host, &req.session_id).await? else {
        return Ok(Value::Null);
    };
    host.call(&provider.service, "changes", encode(&req)?).await
}

async fn probe_usage<H: Host>(host: &H, req: ProbeSandboxUsageReq) -> Result<Value, HostError> {
    encode(&run_probe_usage(host, req).await?)
}

async fn run_probe_usage<H: Host>(
    host: &H,
    req: ProbeSandboxUsageReq,
) -> Result<ProbeSandboxUsageRes, HostError> {
    let now_ms = clock::current_now_ms(req.now_ms);
    let period = clock::period_for_ms(now_ms);
    let providers = filtered_providers(host).await?;
    let cfg = load_pool_config(host).await?;
    let mut errors = BTreeMap::new();
    let targets: Vec<&SandboxProvider> = providers
        .values()
        .filter(|p| req.provider_id.as_deref().is_none_or(|id| id == p.id))
        .collect();
    for provider in targets {
        if !provider.supports_usage_probe {
            continue;
        }
        match call_json::<_, _, SandboxProbeRes>(
            host,
            &provider.service,
            "probe_usage",
            &json!({ "now_ms": now_ms }),
        )
        .await
        {
            Ok(probe) => {
                let policy = effective_policy(&cfg, &provider.id, Some(provider));
                let mut usage = load_usage(host, &period, &provider.id).await?;
                budget::apply_probe(&mut usage, &probe, &policy, &period, now_ms);
                let key = usage_key(&period, &provider.id);
                let _ = store::put(host, USAGE_NAMESPACE, &key, &usage).await;
            }
            Err(err) => {
                errors.insert(provider.id.clone(), err.message);
            }
        }
    }
    let snapshot = build_snapshot(host, req.now_ms).await?;
    let checked = snapshot
        .providers
        .into_iter()
        .filter(|v| req.provider_id.as_deref().is_none_or(|id| id == v.provider.id))
        .collect();
    emit_updated(host).await?;
    Ok(ProbeSandboxUsageRes { checked, errors })
}

async fn export_sync<H: Host>(host: &H) -> Result<Value, HostError> {
    let now_ms = clock::current_now_ms(None);
    let period = clock::period_for_ms(now_ms);
    let pool = load_pool_config(host).await?;
    let providers = filtered_providers(host).await?;
    let mut usage = BTreeMap::new();
    let mut provider_configs = BTreeMap::new();
    for provider in providers.values() {
        let snap = load_usage(host, &period, &provider.id).await?;
        usage.insert(provider.id.clone(), snap);
        if let Ok(cfg) = host
            .call(&provider.service, "export_config", Value::Null)
            .await
            && !cfg.is_null()
        {
            provider_configs.insert(provider.id.clone(), cfg);
        }
    }
    encode(&SandboxPoolSyncPayload {
        pool,
        usage,
        provider_configs,
    })
}

async fn import_sync<H: Host>(
    host: &H,
    payload: SandboxPoolSyncPayload,
) -> Result<Value, HostError> {
    store::put(host, NAMESPACE, POOL_CONFIG_KEY, &payload.pool).await?;
    let providers = filtered_providers(host).await?;
    for (provider_id, snap) in &payload.usage {
        if !snap.period.is_empty() {
            let key = usage_key(&snap.period, provider_id);
            let existing = load_usage(host, &snap.period, provider_id).await?;
            if snap.active_seconds >= existing.active_seconds
                || snap.reconciled_remaining_vm_seconds.is_some()
            {
                let _ = store::put(host, USAGE_NAMESPACE, &key, snap).await;
            }
        }
    }
    for (provider_id, cfg) in &payload.provider_configs {
        if let Some(provider) = providers.get(provider_id) {
            let _ = host
                .call(&provider.service, "import_config", cfg.clone())
                .await;
        }
    }
    emit_updated(host).await?;
    Ok(Value::Null)
}

async fn build_snapshot<H: Host>(
    host: &H,
    now_ms: Option<u64>,
) -> Result<ListSandboxesRes, HostError> {
    let now = clock::current_now_ms(now_ms);
    let period = clock::period_for_ms(now);
    let cfg = load_pool_config(host).await?;
    let mut list: Vec<SandboxProvider> = filtered_providers(host).await?.into_values().collect();
    list.sort_by(budget::order_provider);
    let mut views = Vec::with_capacity(list.len());
    for provider in list {
        let policy = effective_policy(&cfg, &provider.id, Some(&provider));
        let mut usage = load_usage(host, &period, &provider.id).await?;
        usage.remaining_included_pct = budget::compute_remaining_pct(&policy, &usage);
        let (eligible, eligibility_reason) =
            budget::evaluate_eligibility(&provider, &policy, &usage);
        views.push(SandboxProviderView {
            provider,
            budget: policy,
            usage,
            eligible,
            eligibility_reason,
        });
    }
    let mut assignments: BTreeMap<String, String> =
        store::list_map(host, SESSIONS_NAMESPACE).await?;
    assignments.retain(|_, id| views.iter().any(|v| &v.provider.id == id));
    Ok(ListSandboxesRes {
        strategy: cfg.strategy,
        pinned_provider_id: cfg.pinned_provider_id,
        period,
        providers: views,
        session_assignments: assignments,
    })
}

async fn assigned_or_first_ready<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<Option<SandboxProvider>, HostError> {
    let providers = filtered_providers(host).await?;
    if let Some(assigned) = store::get::<String, _>(host, SESSIONS_NAMESPACE, session_id).await?
        && let Some(provider) = providers.get(&assigned)
    {
        return Ok(Some(provider.clone()));
    }
    let mut list: Vec<SandboxProvider> = providers.into_values().collect();
    list.sort_by(budget::order_provider);
    Ok(list.into_iter().next())
}

async fn effective_budget_for<H: Host>(
    host: &H,
    provider_id: &str,
) -> Result<SandboxBudgetPolicy, HostError> {
    let cfg = load_pool_config(host).await?;
    let providers = load_providers(host).await?;
    Ok(effective_policy(&cfg, provider_id, providers.get(provider_id)))
}

fn effective_policy(
    cfg: &SandboxPoolConfig,
    provider_id: &str,
    provider: Option<&SandboxProvider>,
) -> SandboxBudgetPolicy {
    if let Some(over) = cfg.budgets.get(provider_id) {
        return over.clone();
    }
    provider
        .map(|p| p.default_budget.clone())
        .unwrap_or_default()
}

async fn load_pool_config<H: Host>(host: &H) -> Result<SandboxPoolConfig, HostError> {
    Ok(store::get(host, NAMESPACE, POOL_CONFIG_KEY)
        .await?
        .unwrap_or_default())
}

async fn load_providers<H: Host>(
    host: &H,
) -> Result<BTreeMap<String, SandboxProvider>, HostError> {
    Ok(store::get(host, NAMESPACE, PROVIDERS_KEY)
        .await?
        .unwrap_or_default())
}

async fn filtered_providers<H: Host>(
    host: &H,
) -> Result<BTreeMap<String, SandboxProvider>, HostError> {
    let providers = load_providers(host).await?;
    let Some(active) = active_plugins(host).await else {
        return Ok(providers);
    };
    Ok(providers
        .into_iter()
        .filter(|(_, provider)| active.contains(&provider.plugin_id))
        .collect())
}

async fn load_usage<H: Host>(
    host: &H,
    period: &str,
    provider_id: &str,
) -> Result<SandboxUsageSnapshot, HostError> {
    let key = usage_key(period, provider_id);
    Ok(store::get::<SandboxUsageSnapshot, _>(host, USAGE_NAMESPACE, &key)
        .await?
        .unwrap_or_else(|| SandboxUsageSnapshot {
            period: period.to_owned(),
            ..SandboxUsageSnapshot::default()
        }))
}

fn usage_key(period: &str, provider_id: &str) -> String {
    format!("{period}:{provider_id}")
}

fn count_sessions(assignments: &BTreeMap<String, String>) -> BTreeMap<String, u64> {
    let mut counts = BTreeMap::new();
    for provider_id in assignments.values() {
        let entry = counts.entry(provider_id.clone()).or_insert(0_u64);
        *entry = entry.saturating_add(1);
    }
    counts
}

fn no_eligible_provider_error(views: &[SandboxProviderView], excluded: &[String]) -> HostError {
    if views.is_empty() {
        return HostError::new("no_sandboxes", "No sandbox providers are registered.");
    }
    let reasons: Vec<String> = views
        .iter()
        .map(|v| {
            let why = if excluded.iter().any(|id| id == &v.provider.id) {
                "failed on this attempt".to_owned()
            } else {
                v.eligibility_reason
                    .clone()
                    .unwrap_or_else(|| "unavailable".to_owned())
            };
            format!("{}: {why}", v.provider.label)
        })
        .collect();
    HostError::new(
        "sandbox_budget_exhausted",
        format!(
            "No eligible sandbox provider within configured budget ({}). Open Settings -> Sandboxes to check usage or adjust caps.",
            reasons.join("; ")
        ),
    )
}

#[derive(Deserialize)]
struct KernelStatusRes {
    plugins: Vec<PluginStatusEntry>,
}

#[derive(Deserialize)]
struct PluginStatusEntry {
    id: String,
    state: Value,
}

async fn active_plugins<H: Host>(host: &H) -> Option<BTreeSet<String>> {
    let status = host
        .call(services::KERNEL_CONTROL, "status", Value::Null)
        .await
        .ok()?;
    let parsed: KernelStatusRes = serde_json::from_value(status).ok()?;
    Some(
        parsed
            .plugins
            .into_iter()
            .filter(|entry| entry.state.as_str() == Some("Active"))
            .map(|entry| entry.id)
            .collect(),
    )
}

async fn emit_updated<H: Host>(host: &H) -> Result<(), HostError> {
    host.emit(
        topics::UI_UPDATED,
        json!({ "kind": "sandboxes", "plugin_id": ID }),
    )
    .await
}

fn payload_str(payload: &Value, key: &str) -> Option<String> {
    payload
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn ok_res(message: Option<String>) -> UiActionRes {
    UiActionRes {
        ok: true,
        message,
        data: Value::Null,
    }
}

fn failed(message: String) -> UiActionRes {
    UiActionRes {
        ok: false,
        message: Some(message),
        data: Value::Null,
    }
}

fn unknown(service: &str, method: &str) -> HostError {
    HostError::new(
        "unknown_method",
        format!("unsupported call {service}.{method}"),
    )
}

async fn cloud_selected<H: Host>(host: &H) -> Result<bool, HostError> {
    Ok(store::get::<String, _>(host, "runtimes", "default")
        .await?
        .is_some_and(|id| id != "local"))
}
