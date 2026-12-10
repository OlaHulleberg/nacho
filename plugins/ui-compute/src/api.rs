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
use crate::manifest::{
    ID, OVERLAY_SERVICE, OVERLAY_SLOT, REPLACED_SECTIONS, SETTINGS_ORDER, SETTINGS_SECTION_ID,
    SETTINGS_SLOT, UI_SERVICE, UI_SHELL_SERVICE,
};
use crate::model;
use crate::provider_actions;
use crate::state;
use crate::ui;

const ACP_UI_SERVICE: &str = "service.ui.acp_remote";

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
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
        (UI_SERVICE, "render_ui") => render_page_surface(host).await,
        (OVERLAY_SERVICE, "render_ui") => render_overlay_surface(host).await,
        (UI_SERVICE | OVERLAY_SERVICE, "ui_action") => ui_action(host, decode(input)?).await,
        _ => Err(unknown(service, method)),
    }
}

async fn render_page_surface<H: Host>(host: &H) -> Result<Value, HostError> {
    let view = model::load(host).await;
    let ui_state = state::load(host).await;
    let surface = UiSurface {
        id: "nacho.ui-compute.settings".to_owned(),
        plugin_id: ID.to_owned(),
        service: UI_SERVICE.to_owned(),
        priority: 100,
        root: ui::page::render_page(&view, &ui_state),
    };
    encode(&surface)
}

async fn render_overlay_surface<H: Host>(host: &H) -> Result<Value, HostError> {
    let ui_state = state::load(host).await;
    let root = if ui_state.active_sheet.is_some() {
        let view = model::load(host).await;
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
    dispatch_auth_action(host, req).await
}

async fn dispatch_defaults_action<H: Host>(
    host: &H,
    req: &UiActionReq,
) -> Result<Option<UiActionRes>, HostError> {
    let res = match req.action_id.as_str() {
        "set_budget_cap" => action_set_budget_cap(host, &req.payload).await?,
        "open_custom_budget_cap" => action_open_custom_budget_cap(host).await?,
        "set_custom_budget_cap" => action_set_custom_budget_cap(host, &req.payload).await?,
        "set_overage" => action_set_overage(host, &req.payload).await?,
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
        "select_default_agent" => agent_actions::select_default_agent(host, &req.payload).await?,
        "select_default_model" => agent_actions::select_default_model(host, &req.payload).await?,
        "set_default_runtime" => agent_actions::set_default_runtime(host, &req.payload).await?,
        "save_api_provider" => agent_actions::save_api_provider(host, &req.payload).await?,
        "test_api_provider" => agent_actions::test_api_provider(host, &req.payload).await?,
        "clear_api_provider" => agent_actions::clear_api_provider(host, &req.payload).await?,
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
    let view = model::load(host).await;
    if view.active_host_ready()
        && let Some(acp) = &view.acp
    {
        let _ = host.call(services::ACP_REMOTE, "check_health", Value::Null).await;
        for h in &acp.harnesses {
            if h.auth.is_some() {
                let _ = call_void(
                    host,
                    services::ACP_REMOTE,
                    "auth_status",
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
    auth_actions::cancel_pending_if_any(host, &ui_state).await;
    ui_state.active_sheet = None;
    state::save(host, &ui_state).await?;
    emit_updated(host).await?;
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
    let res: UiActionRes = decode(out)?;
    emit_updated(host).await?;
    Ok(res)
}

async fn action_set_budget_cap<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let raw = payload
        .get("safety_margin_pct")
        .and_then(Value::as_u64)
        .unwrap_or(90);
    let pct = if raw == 0 { 0 } else { raw.clamp(1, 100) as u8 };
    apply_budget_cap(host, pct).await
}

async fn action_open_custom_budget_cap<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let mut ui_state = state::load(host).await;
    ui_state.custom_budget_cap = !ui_state.custom_budget_cap;
    state::save(host, &ui_state).await?;
    emit_updated(host).await?;
    Ok(ok_res(None))
}

async fn action_set_custom_budget_cap<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(raw) = extract_input(payload, "compute-custom-cap") else {
        return Ok(failed("Enter a percentage between 1 and 100".to_owned()));
    };
    let cleaned = raw.trim().trim_end_matches('%').trim();
    let Ok(parsed) = cleaned.parse::<u8>() else {
        return Ok(failed("Enter a whole number between 1 and 100".to_owned()));
    };
    if parsed == 0 || parsed > 100 {
        return Ok(failed("Compute quota cap must be between 1% and 100%".to_owned()));
    }
    apply_budget_cap(host, parsed).await
}

async fn apply_budget_cap<H: Host>(host: &H, pct: u8) -> Result<UiActionRes, HostError> {
    let view = model::load(host).await;
    if let Some(sb) = &view.sandboxes {
        for p in &sb.providers {
            let mut budget = p.budget.clone();
            budget.safety_margin_pct = pct;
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
    ui_state.custom_budget_cap = false;
    state::save(host, &ui_state).await?;
    emit_updated(host).await?;
    let msg = if pct == 0 {
        "Compute quota cap turned off".to_owned()
    } else {
        format!("Compute quota cap set to {pct}%")
    };
    Ok(ok_res(Some(msg)))
}

async fn action_set_overage<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let allow = payload
        .get("checked")
        .or_else(|| payload.get("allow_overage"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let view = model::load(host).await;
    if let Some(sb) = &view.sandboxes {
        for p in &sb.providers {
            let mut budget = p.budget.clone();
            budget.allow_overage = allow;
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
    emit_updated(host).await?;
    Ok(ok_res(None))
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
