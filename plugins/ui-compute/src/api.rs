use nacho_contracts::acp_remote::AcpHarnessAuthReq;
use nacho_contracts::sandbox::{
    LoadBalanceStrategy, ProbeSandboxUsageReq, SetSandboxBudgetReq, SetSandboxStrategyReq,
};
use nacho_contracts::services;
use nacho_contracts::topics;
use nacho_contracts::ui::{UiActionReq, UiActionRes, UiSurface};
use serde_json::{Value, json};

use crate::agent_actions;
use crate::auth_actions;
use crate::host::{Host, HostError, call_void, decode, encode};
use crate::integration_actions;
use crate::manifest::{
    ID, OVERLAY_SERVICE, OVERLAY_SLOT, REPLACED_SECTIONS, SETTINGS_ORDER, SETTINGS_SECTION_ID,
    SETTINGS_SLOT, UI_SERVICE, UI_SHELL_SERVICE,
};
use crate::model;
use crate::provider_actions;
use crate::state;
use crate::ui;

const ACP_UI_SERVICE: &str = "service.ui.acp_remote";
const AUTH_STALE_MS: u64 = 600_000;
const VERSION_STALE_MS: u64 = 3_600_000;
const AUTO_SYNC_COOLDOWN_MS: u64 = 60_000;

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    let _ = call_void(
        host,
        UI_SHELL_SERVICE,
        "unregister_plugin",
        &json!({ "plugin_id": ID }),
    )
    .await;
    let section = json!({
        "id": SETTINGS_SECTION_ID,
        "plugin_id": ID,
        "label": "Agents",
        "icon": "sparkles",
        "slot": SETTINGS_SLOT,
        "order": SETTINGS_ORDER,
        "replaces": REPLACED_SECTIONS,
    });
    let _ = call_void(host, UI_SHELL_SERVICE, "register_settings_section", &section).await;
    let page_slot = json!({
        "id": "nacho.ui-compute.settings",
        "plugin_id": ID,
        "service": UI_SERVICE,
        "slot": SETTINGS_SLOT,
        "priority": 100,
        "scoped_invalidation": true,
    });
    let _ = call_void(host, UI_SHELL_SERVICE, "register_slot_provider", &page_slot).await;
    let overlay_slot = json!({
        "id": "nacho.ui-compute.overlay",
        "plugin_id": ID,
        "service": OVERLAY_SERVICE,
        "slot": OVERLAY_SLOT,
        "priority": 120,
        "scoped_invalidation": true,
    });
    let _ = call_void(host, UI_SHELL_SERVICE, "register_slot_provider", &overlay_slot).await;
    let step = json!({
        "id": "nacho.ui-compute.onboarding", "slot": "onboarding:step",
        "plugin_id": ID, "service": UI_SERVICE, "priority": 30, "scoped_invalidation": true,
        "metadata": {"label":"Agents", "icon":"sparkles", "kind":"agents", "requires":services::ACP_REMOTE}
    });
    let _ = call_void(host, UI_SHELL_SERVICE, "register_slot_provider", &step).await;
    state::clear_stale_on_mount(host).await;
    Ok(())
}

#[cfg(feature = "native")]
pub(crate) async fn unmount<H: Host>(host: &H) -> Result<(), HostError> {
    let _ = call_void(
        host,
        UI_SHELL_SERVICE,
        "unregister_plugin",
        &json!({ "plugin_id": ID }),
    )
    .await;
    Ok(())
}

pub(crate) async fn dispatch<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    match (service, method) {
        (UI_SERVICE, "onboarding_agents") => {
            let input = json!({"cached_only": true});
            let response = host.call(services::ACP_REMOTE, "list", input).await?;
            encode(&ui::agents::onboarding_rows(decode(response)?))
        }
        (UI_SERVICE, "render_ui") => render_page_surface(host).await,
        (OVERLAY_SERVICE, "render_ui") => render_overlay_surface(host).await,
        (UI_SERVICE | OVERLAY_SERVICE, "ui_action") => ui_action(host, decode(input)?).await,
        _ => Err(unknown(service, method)),
    }
}

async fn render_page_surface<H: Host>(host: &H) -> Result<Value, HostError> {
    let mut ui_state = state::load(host).await;
    let view = model::load_cached(host, ui_state.host_check.as_ref()).await;
    maybe_trigger_stale_acp_sync(host, &view, &mut ui_state).await;
    let surface = UiSurface {
        id: "nacho.ui-compute.settings".to_owned(),
        plugin_id: ID.to_owned(),
        service: UI_SERVICE.to_owned(),
        priority: 100,
        root: ui::page::render_page(&view, &ui_state),
    };
    encode(&surface)
}

async fn maybe_trigger_stale_acp_sync<H: Host>(
    host: &H,
    view: &model::ComputeView,
    ui_state: &mut state::ComputeUiState,
) {
    let Some(acp) = &view.acp else {
        return;
    };
    if !view.active_host_ready() {
        return;
    }
    let now = state::now_epoch_ms();
    if !has_stale_acp_status(view, acp, now) {
        return;
    }
    if ui_state
        .last_acp_sync_ms
        .is_some_and(|last| last > 0 && now.saturating_sub(last) < AUTO_SYNC_COOLDOWN_MS)
    {
        return;
    }
    ui_state.last_acp_sync_ms = Some(now);
    let _ = state::save(host, ui_state).await;
    let _ = host
        .call(
            services::ACP_REMOTE,
            "sync_stale_status",
            json!({ "defer": true }),
        )
        .await;
}

fn has_stale_acp_status(
    view: &model::ComputeView,
    acp: &nacho_contracts::acp_remote::ListAcpRemoteRes,
    now_ms: u64,
) -> bool {
    acp.harnesses.iter().filter(|h| h.enabled).any(|h| {
        let auth_stale = h.auth.is_some()
            && is_ts_stale(
                view.auth_for(&h.id).and_then(|st| st.checked_at_ms),
                now_ms,
                AUTH_STALE_MS,
            );
        let ver_stale = h.update.is_some()
            && is_ts_stale(
                view.version_for(&h.id).and_then(|st| st.checked_at_ms),
                now_ms,
                VERSION_STALE_MS,
            );
        auth_stale || ver_stale
    })
}

fn is_ts_stale(checked_at_ms: Option<u64>, now_ms: u64, ttl_ms: u64) -> bool {
    let Some(checked) = checked_at_ms else {
        return true;
    };
    now_ms.saturating_sub(checked) >= ttl_ms
}

async fn render_overlay_surface<H: Host>(host: &H) -> Result<Value, HostError> {
    let ui_state = state::load(host).await;
    let root = if ui_state.active_sheet.is_some() {
        let view = model::load_cached(host, ui_state.host_check.as_ref()).await;
        ui::sheets::render_overlay(&view, &ui_state)
    } else {
        nacho_contracts::ui::UiNode::Spacer
    };
    let surface = UiSurface {
        id: "nacho.ui-compute.overlay".to_owned(),
        plugin_id: ID.to_owned(),
        service: OVERLAY_SERVICE.to_owned(),
        priority: 120,
        root,
    };
    encode(&surface)
}

async fn ui_action<H: Host>(host: &H, req: UiActionReq) -> Result<Value, HostError> {
    let res = match req.action_id.as_str() {
        "check_all" => action_check_all(host).await?,
        "dismiss_banner" => action_dismiss_banner(host).await?,
        "open_provider" => provider_actions::open_provider(host, &req.payload).await?,
        "toggle_compute_enabled" => {
            provider_actions::toggle_compute_enabled(host, &req.payload).await?
        }
        "recheck_provider_connect" => provider_actions::recheck_provider_connect(host).await?,
        "run_provider_action" => provider_actions::run_provider_action(host, &req.payload).await?,
        "submit_provider_field" => {
            provider_actions::submit_provider_field(host, &req.payload).await?
        }
        "close_sheet" => action_close_sheet(host).await?,
        "select_host" | "toggle_harness" | "toggle_mcp_only" | "set_idle_timeout"
        | "set_mcp_base_url" => forward_acp_action(host, &req).await?,
        _ => dispatch_secondary_action(host, &req).await?,
    };
    encode(&res)
}

async fn dispatch_secondary_action<H: Host>(
    host: &H,
    req: &UiActionReq,
) -> Result<UiActionRes, HostError> {
    if let Some(res) = dispatch_defaults_action(host, req).await? {
        return Ok(res);
    }
    if let Some(res) = dispatch_agent_action(host, req).await? {
        return Ok(res);
    }
    if let Some(res) = dispatch_integration_action(host, req).await? {
        return Ok(res);
    }
    dispatch_auth_action(host, req).await
}

async fn dispatch_defaults_action<H: Host>(
    host: &H,
    req: &UiActionReq,
) -> Result<Option<UiActionRes>, HostError> {
    let res = match req.action_id.as_str() {
        "set_spend_mode" => action_set_spend_mode(host, &req.payload).await?,
        "set_budget_cap" => action_set_budget_cap(host, &req.payload).await?,
        "set_overage_cap" => action_set_overage_cap(host, &req.payload).await?,
        "open_custom_overage_cap" => action_open_custom_overage_cap(host).await?,
        "set_custom_overage_cap" => action_set_custom_overage_cap(host, &req.payload).await?,
        "set_routing" => action_set_routing(host, &req.payload).await?,
        _ => return Ok(None),
    };
    Ok(Some(res))
}

async fn dispatch_agent_action<H: Host>(
    host: &H,
    req: &UiActionReq,
) -> Result<Option<UiActionRes>, HostError> {
    let res = match req.action_id.as_str() {
        "toggle_expand_agent" => agent_actions::toggle_expand_agent(host, &req.payload).await?,
        "toggle_expand_api_provider" => {
            agent_actions::toggle_expand_api_provider(host, &req.payload).await?
        }
        "set_default_runtime" => agent_actions::set_default_runtime(host, &req.payload).await?,
        "save_api_provider" => agent_actions::save_api_provider(host, &req.payload).await?,
        "test_api_provider" => agent_actions::test_api_provider(host, &req.payload).await?,
        "clear_api_provider" => agent_actions::clear_api_provider(host, &req.payload).await?,
        "check_cli_updates" => agent_actions::check_cli_updates(host).await?,
        "update_cli_harness" => agent_actions::update_cli_harness(host, &req.payload).await?,
        _ => return Ok(None),
    };
    Ok(Some(res))
}

async fn dispatch_integration_action<H: Host>(
    host: &H,
    req: &UiActionReq,
) -> Result<Option<UiActionRes>, HostError> {
    let res = match req.action_id.as_str() {
        "install_harness" => integration_actions::install_harness(host, &req.payload).await?,
        "refresh_integrations" => {
            integration_actions::refresh_integrations(host, &req.payload).await?
        }
        "open_integration_connect" => {
            integration_actions::open_integration_connect(host, &req.payload).await?
        }
        "start_integration_oauth" => {
            integration_actions::start_integration_oauth(host, &req.payload).await?
        }
        "connect_integration_key" => {
            integration_actions::connect_integration_key(host, &req.payload).await?
        }
        "disconnect_integration" => {
            integration_actions::disconnect_integration(host, &req.payload).await?
        }
        "reset_integration_attempt" => integration_actions::reset_integration_attempt(host).await?,
        _ => return Ok(None),
    };
    Ok(Some(res))
}

async fn dispatch_auth_action<H: Host>(
    host: &H,
    req: &UiActionReq,
) -> Result<UiActionRes, HostError> {
    match req.action_id.as_str() {
        "sign_in" | "open_harness_auth" => auth_actions::open_harness_auth(host, &req.payload).await,
        "poll_harness_auth" => auth_actions::poll_harness_auth(host, &req.payload).await,
        "submit_harness_code" => auth_actions::submit_harness_code(host, &req.payload).await,
        "submit_harness_key" => auth_actions::submit_harness_key(host, &req.payload).await,
        "check_harness_auth" => auth_actions::check_harness_auth(host, &req.payload).await,
        "logout_harness" => auth_actions::logout_harness(host, &req.payload).await,
        "open_auth_url" => auth_actions::open_auth_url(host, &req.payload).await,
        other => Ok(failed(format!("Unsupported agents action: {other}"))),
    }
}

async fn action_check_all<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let _ = call_void(
        host,
        services::SANDBOXES,
        "probe_usage",
        &ProbeSandboxUsageReq {
            provider_id: None,
            now_ms: None,
        },
    )
    .await;
    let view = model::load_fresh(host).await;
    if view.active_host_ready()
        && let Some(acp) = &view.acp
    {
        if let Some(active) = view.active_acp_host()
            && !crate::connection::check_host(host, active).await
        {
            emit_updated(host).await?;
            return Ok(ok_res(None));
        }
        let _ = host
            .call(
                services::ACP_REMOTE,
                "check_versions",
                json!({ "force": true }),
            )
            .await;
        for h in &acp.harnesses {
            if h.auth.is_some() {
                let method = if model::is_multi_provider_harness(h) {
                    "list_integrations"
                } else {
                    "auth_status"
                };
                let _ = call_void(
                    host,
                    services::ACP_REMOTE,
                    method,
                    &AcpHarnessAuthReq {
                        harness_id: h.id.clone(),
                    },
                )
                .await;
            }
        }
    }
    let mut ui_state = state::load(host).await;
    ui_state.banner = Some("Checked agents and compute hosts".to_owned());
    state::save(host, &ui_state).await?;
    emit_updated(host).await?;
    Ok(ok_res(ui_state.banner.clone()))
}

async fn action_dismiss_banner<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let mut ui_state = state::load(host).await;
    ui_state.banner = None;
    state::save(host, &ui_state).await?;
    emit_updated(host).await?;
    Ok(ok_res(None))
}

async fn action_close_sheet<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let mut ui_state = state::load(host).await;
    let old = ui_state.clone();
    ui_state.replace_sheet(None);
    state::save(host, &ui_state).await?;
    emit_updated(host).await?;
    auth_actions::cancel_pending_if_any(host, &old).await;
    Ok(ok_res(None))
}

async fn forward_acp_action<H: Host>(
    host: &H,
    req: &UiActionReq,
) -> Result<UiActionRes, HostError> {
    let forwarded = UiActionReq {
        surface_id: "nacho.acp-remote.settings".to_owned(),
        plugin_id: "nacho.acp-remote".to_owned(),
        service: ACP_UI_SERVICE.to_owned(),
        action_id: req.action_id.clone(),
        payload: req.payload.clone(),
    };
    let out = host.call(ACP_UI_SERVICE, "ui_action", encode(&forwarded)?).await?;
    let mut res: UiActionRes = decode(out)?;
    if req.action_id == "set_mcp_base_url" && res.ok {
        let mut ui = state::load(host).await;
        ui.saved_field = Some("compute-mcp-base".to_owned());
        state::save(host, &ui).await?;
        res.message = None;
    }
    emit_updated(host).await?;
    Ok(res)
}

async fn action_set_spend_mode<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let mode = payload
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("included");
    update_all_budgets(host, |budget| match mode {
        "overage" => {
            budget.allow_overage = true;
            budget.safety_margin_pct = 100;
            if budget.max_overage_cents.is_none() {
                budget.max_overage_cents = Some(500);
            }
        }
        "unlimited" => {
            budget.allow_overage = true;
            budget.safety_margin_pct = 100;
            budget.max_overage_cents = None;
        }
        _ => {
            budget.allow_overage = false;
            budget.max_overage_cents = None;
            if budget.safety_margin_pct == 0 {
                budget.safety_margin_pct = 90;
            }
        }
    })
    .await?;
    Ok(ok_res(None))
}

async fn action_set_budget_cap<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let pct = payload
        .get("safety_margin_pct")
        .and_then(Value::as_u64)
        .unwrap_or(90)
        .min(100) as u8;
    update_all_budgets(host, |budget| {
        budget.allow_overage = false;
        budget.max_overage_cents = None;
        budget.safety_margin_pct = pct;
    })
    .await?;
    Ok(ok_res(Some(format!("Compute cap set to {pct}%"))))
}

async fn action_set_overage_cap<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let cents = payload
        .get("max_overage_cents")
        .and_then(Value::as_u64)
        .unwrap_or(500)
        .max(100);
    update_all_budgets(host, |budget| {
        budget.allow_overage = true;
        budget.safety_margin_pct = 100;
        budget.max_overage_cents = Some(cents);
    })
    .await?;
    Ok(ok_res(None))
}

async fn action_open_custom_overage_cap<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let mut ui_state = state::load(host).await;
    ui_state.custom_overage_cap = !ui_state.custom_overage_cap;
    state::save(host, &ui_state).await?;
    emit_updated(host).await?;
    Ok(ok_res(None))
}

async fn action_set_custom_overage_cap<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(raw) = extract_input(payload, "compute-custom-overage") else {
        return Ok(failed("Enter a dollar amount (e.g. 5 or 12.50)".to_owned()));
    };
    let Some(cents) = parse_usd_cents(&raw) else {
        return Ok(failed("Enter a positive USD amount (e.g. 5 or 12.50)".to_owned()));
    };
    update_all_budgets(host, |budget| {
        budget.allow_overage = true;
        budget.safety_margin_pct = 100;
        budget.max_overage_cents = Some(cents);
    })
    .await?;
    Ok(ok_res(Some(format!(
        "Compute overage cap set to +${:.2}/mo",
        cents as f64 / 100.0
    ))))
}

async fn update_all_budgets<H: Host>(
    host: &H,
    mut update: impl FnMut(&mut nacho_contracts::sandbox::SandboxBudgetPolicy),
) -> Result<(), HostError> {
    let view = model::load(host).await;
    if let Some(sb) = &view.sandboxes {
        for p in &sb.providers {
            let mut budget = p.budget.clone();
            update(&mut budget);
            let _ = call_void(
                host,
                services::SANDBOXES,
                "set_budget",
                &SetSandboxBudgetReq {
                    provider_id: p.provider.id.clone(),
                    budget,
                },
            )
            .await;
        }
    }
    let mut ui_state = state::load(host).await;
    ui_state.custom_overage_cap = false;
    state::save(host, &ui_state).await?;
    emit_updated(host).await
}

fn parse_usd_cents(raw: &str) -> Option<u64> {
    let cleaned = raw
        .trim()
        .trim_start_matches('+')
        .trim_start_matches('$')
        .trim();
    let dollars: f64 = cleaned.parse().ok()?;
    if !dollars.is_finite() || dollars <= 0.0 || dollars > 10_000.0 {
        return None;
    }
    let cents = (dollars * 100.0).round() as u64;
    (cents > 0).then_some(cents)
}

async fn action_set_routing<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let mode = payload
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("auto");
    let req = if mode == "manual" {
        let provider_id = payload
            .get("provider_id")
            .and_then(Value::as_str)
            .map(str::to_owned);
        SetSandboxStrategyReq {
            strategy: LoadBalanceStrategy::Manual,
            pinned_provider_id: provider_id,
        }
    } else {
        SetSandboxStrategyReq {
            strategy: LoadBalanceStrategy::HeadroomWeighted,
            pinned_provider_id: None,
        }
    };
    call_void(host, services::SANDBOXES, "set_strategy", &req).await?;
    emit_updated(host).await?;
    Ok(ok_res(None))
}

pub(crate) fn extract_input(payload: &Value, key: &str) -> Option<String> {
    for candidate in [key, "value"] {
        if let Some(val) = payload.get(candidate).and_then(Value::as_str) {
            let t = val.trim();
            if !t.is_empty() {
                return Some(t.to_owned());
            }
        }
    }
    payload
        .get("fields")
        .and_then(|f| {
            f.get(key)
                .or_else(|| f.as_object().and_then(|obj| obj.values().next()))
        })
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

pub(crate) async fn emit_updated<H: Host>(host: &H) -> Result<(), HostError> {
    host.emit(
        topics::UI_UPDATED,
        json!({ "kind": "ui_compute", "plugin_id": ID }),
    )
    .await
}

pub(crate) fn ok_res(message: Option<String>) -> UiActionRes {
    UiActionRes {
        ok: true,
        message,
        data: Value::Null,
    }
}

pub(crate) fn failed(message: String) -> UiActionRes {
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
