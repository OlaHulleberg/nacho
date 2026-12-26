mod complete;
mod managed;
mod pause;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use nacho_contracts::acp_remote::{
    AcpAuthState, AcpCheckVersionsReq, AcpConfigField, AcpDiscoveredCatalog, AcpDismissUpdateReq,
    AcpHarnessAuthReq, AcpHarnessProfile, AcpHostDescriptor, AcpHostEndpoint, AcpHostKind,
    AcpHostReadiness, AcpHostStatusRes, AcpProxyDeleteReq, AcpProxyTurnReq, AcpRemoteConfig,
    AcpSessionReq, AcpUpdatePhase, EnsureAcpEndpointReq, ListAcpRemoteRes,
    RegisterAcpHarnessReq, RegisterAcpHostReq, SetAcpHostEnabledReq, UnregisterAcpHarnessReq,
    UnregisterAcpHostReq,
};
use nacho_contracts::agent::{ExternalTurnReq, ExternalTurnRes, PreTurnPayload};
use nacho_contracts::http::{
    HttpRequest, HttpResponse, HttpStreamReq, SseDeltaExtractor, SseMatchClause,
};
use nacho_contracts::providers::{KeySource, ProviderPreset, RegisterProviderReq};
use nacho_contracts::services;
use nacho_contracts::timer::ScheduleTimerReq;
use nacho_contracts::topics;
use nacho_contracts::ui::{UiActionReq, UiActionRes, UiSurface};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::auth;
use crate::cloud;
use crate::host::{Host, HostError, call_json, call_void, decode, encode};
use crate::integrations;
use crate::manifest::{
    CONFIG_KEY, HARNESSES_KEY, HOSTS_KEY, ID, NAMESPACE, PROVIDER_ID, REFRESH_CLOUD_LIST_TOPIC,
    SETTINGS_SECTION_ID, SETTINGS_SLOT, STATIC_HOST_ID, SYNC_STALE_STATUS_TOPIC, UI_SERVICE,
    UI_SHELL_SERVICE,
};
use crate::models;
use crate::store;
use crate::stream;
use crate::sync;
use crate::ui;
use crate::updates;
use crate::usage;

const ACCESS_ID_HEADER: &str = "CF-Access-Client-Id";
const ACCESS_SECRET_HEADER: &str = "CF-Access-Client-Secret";

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    let section = json!({
        "id": SETTINGS_SECTION_ID,
        "plugin_id": ID,
        "label": "ACP Agents",
        "icon": "terminal",
        "slot": SETTINGS_SLOT,
        "order": 36
    });
    let _ = call_void(host, UI_SHELL_SERVICE, "register_settings_section", &section).await;
    register_slot(host, "nacho.acp-remote.settings", SETTINGS_SLOT, 100).await;
    let cfg = load_config(host).await?;
    sync_provider_preset(host, &cfg).await;
    if !cloud::selected(host).await? {
        updates::schedule_startup_check(host).await;
    }
    Ok(())
}

async fn register_slot<H: Host>(host: &H, id: &str, slot: &str, priority: i32) {
    let req = json!({
        "id": id,
        "plugin_id": ID,
        "service": UI_SERVICE,
        "slot": slot,
        "priority": priority,
        "scoped_invalidation": true
    });
    let _ = call_void(host, UI_SHELL_SERVICE, "register_slot_provider", &req).await;
}

const DEFER_SYNC_DELAY_MS: u64 = 10;

fn is_deferred_sync(input: &Value) -> bool {
    input["defer"] == true || input["background"] == true
}

fn strip_defer_flags(input: Value) -> Value {
    match input {
        Value::Object(mut map) => {
            map.remove("defer");
            map.remove("background");
            Value::Object(map)
        }
        other => other,
    }
}

async fn schedule_deferred_stale_sync<H: Host>(
    host: &H,
    input: Value,
) -> Result<Value, HostError> {
    let req = ScheduleTimerReq {
        timer_id: Some(SYNC_STALE_STATUS_TOPIC.to_owned()),
        delay_ms: DEFER_SYNC_DELAY_MS,
        topic: SYNC_STALE_STATUS_TOPIC.to_owned(),
        payload: strip_defer_flags(input),
        owner_plugin_id: ID.to_owned(),
    };
    let _ = call_void(host, services::TIMER, "schedule", &req).await;
    Ok(json!({ "scheduled": true }))
}

async fn run_deferred_stale_sync<H: Host>(host: &H, payload: Value) -> Result<(), HostError> {
    let clean = strip_defer_flags(payload);
    if let Some(runtime) = cloud::runtime(host).await? {
        let _ = cloud::forward(host, &runtime, services::ACP_REMOTE, "sync_stale_status", clean)
            .await;
        return Ok(());
    }
    let _ = sync::sync_stale_status_rpc(host, clean).await?;
    Ok(())
}

pub(crate) async fn handle_event<H: Host>(
    host: &H,
    topic: &str,
    payload: Value,
) -> Result<(), HostError> {
    if topic == REFRESH_CLOUD_LIST_TOPIC {
        return cloud::refresh_list(host, payload).await;
    }
    if topic == SYNC_STALE_STATUS_TOPIC {
        return run_deferred_stale_sync(host, payload).await;
    }
    if topic == topics::UI_UPDATED {
        return handle_ui_updated(host, &payload).await;
    }
    if cloud::selected(host).await? {
        return Ok(());
    }
    updates::handle_event(host, topic, payload).await
}

pub(crate) async fn forward_cancel(host: &impl Host, payload: Value) {
    if let Some(session_id) = payload["session_id"]
        .as_str()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        && let Some(turn) = crate::operation::active_turn(host, session_id).await
        && payload["turn_id"].as_u64().is_none_or(|id| id == turn.turn_id)
    {
        let req = CancelSession {
            session_id: session_id.to_owned(),
            turn_id: Some(turn.turn_id),
        };
        if let Some(endpoint) = turn.endpoint() {
            post_cancel(host, req, endpoint).await;
        } else {
            let _ = cancel_session(host, req).await;
        }
    }
}

async fn handle_ui_updated<H: Host>(host: &H, payload: &Value) -> Result<(), HostError> {
    if payload["host_reset"] == true {
        let host_id = payload["host_id"]
            .as_str()
            .or_else(|| payload["payload"]["host_id"].as_str())
            .filter(|id| !id.trim().is_empty());
        if let Some(host_id) = host_id {
            updates::clear_host_version_statuses(host, host_id).await?;
        }
        return Ok(());
    }
    if !matches!(
        payload["kind"].as_str(),
        Some("runtime" | "runtimes" | "sync_pull")
    ) {
        return Ok(());
    }
    if let Some(runtime) = cloud::runtime(host).await? {
        return cloud::reconcile_on_update(host, &runtime, payload["pool_changed"] == true).await;
    }
    let cfg = load_config(host).await?;
    sync_provider_preset(host, &cfg).await;
    Ok(())
}

#[cfg(feature = "native")]
pub(crate) async fn unmount<H: Host>(host: &H) -> Result<(), HostError> {
    let _ = call_void(
        host,
        services::TIMER,
        "cancel_owner",
        &nacho_contracts::timer::CancelOwnerTimersReq {
            owner_plugin_id: ID.to_owned(),
        },
    )
    .await;
    let _ = call_void(host, UI_SHELL_SERVICE, "unregister_plugin", &json!({ "plugin_id": ID })).await;
    let _ = call_void(
        host,
        services::PROVIDERS,
        "unregister_provider",
        &json!({ "id": PROVIDER_ID }),
    )
    .await;
    if !cloud::selected(host).await.unwrap_or(false)
        && let Ok(harnesses) = load_harnesses(host).await
    {
        for id in harnesses.keys() {
            let _ = call_void(
                host,
                services::PROVIDERS,
                "unregister_provider",
                &json!({ "id": harness_provider_id(id) }),
            )
            .await;
        }
    }
    Ok(())
}

pub(crate) fn intercept_pre_turn(payload: Value) -> Result<Value, HostError> {
    let mut pre: PreTurnPayload = decode(payload)?;
    let p = pre.model_config.provider.as_str();
    if p == PROVIDER_ID || p == "acp-remote" || p.starts_with("acp:") {
        pre.external_loop_service = Some(services::ACP_REMOTE.to_owned());
    }
    encode(&pre)
}

pub(crate) async fn dispatch<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if service == crate::manifest::UPDATE_SERVICE {
        return managed::dispatch(host, method, input).await;
    }
    if method == "render_ui" && service != UI_SERVICE {
        return Err(unknown(service, method));
    }
    if service == services::ACP_REMOTE && method == "sync_stale_status" && is_deferred_sync(&input)
    {
        return schedule_deferred_stale_sync(host, input).await;
    }
    if service == services::ACP_REMOTE
        && method == "complete"
        && let Some(runtime) = cloud::runtime(host).await?
        && runtime != "pool"
    {
        return forward_desktop_complete(host, &runtime, service, method, input).await;
    }
    if !matches!(
        method,
        "register_host"
            | "unregister_host"
            | "register_harness"
            | "register_agent_harness"
            | "unregister_harness"
            | "complete"
            | "run_external_turn"
            | "resume_external_turn"
            | "steer_external_turn"
            | "pause_session"
            | "delete_session"
    ) && let Some(runtime) = cloud::runtime(host).await?
    {
        if method == "render_ui" {
            let Some(projection) = cloud::cached(host, &runtime).await? else {
                return Ok(Value::Null);
            };
            return render_ui(&input, &projection.snapshot);
        }
        return cloud::forward(host, &runtime, service, method, input).await;
    }
    dispatch_local(host, service, method, input).await
}

async fn forward_desktop_complete<H: Host>(
    host: &H,
    runtime: &str,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    let projection = cloud::cached(host, runtime)
        .await?
        .filter(|p| p.fast_text_ready)
        .ok_or_else(crate::grant::unavailable)?;
    let provider = input["config"]["provider"].as_str().unwrap_or_default();
    let id = complete::harness_id(provider)?;
    if projection.snapshot.harnesses.iter()
        .any(|h| h.id == id && h.launch.agent_only.is_some())
    {
        return Err(crate::grant::agent_only());
    }
    cloud::forward(host, runtime, service, method, input).await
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
    if service != services::ACP_REMOTE {
        return Err(unknown(service, method));
    }
    dispatch_remote(host, method, input).await
}

async fn dispatch_remote<H: Host>(
    host: &H,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    match method {
        "pause_session" => pause::pause_session(host, decode(input)?).await,
        "steer_external_turn" => steer_external_turn(host, decode(input)?).await,
        "complete" => complete::complete(host, decode(input)?).await,
        "register_host" | "unregister_host" | "set_host_enabled" | "register_harness"
        | "register_agent_harness" | "unregister_harness" | "list" | "set_config" | "set_mcp_base_url" => {
            dispatch_registry(host, method, input).await
        }
        "run_external_turn" | "resume_external_turn" | "cancel_session" | "delete_session" | "sleep_host"
        | "check_health" => dispatch_session(host, method, input).await,
        "auth_status"
        | "start_auth"
        | "poll_auth"
        | "submit_auth"
        | "cancel_auth"
        | "set_auth_key"
        | "logout_auth"
        | "install_harness"
        | "list_integrations"
        | "connect_integration_key"
        | "start_integration_oauth"
        | "disconnect_integration" => dispatch_auth(host, method, input).await,
        "refresh_models" => models::refresh_models_rpc(host, decode(input)?).await,
        "list_models" => models::list_models_rpc(host, input).await,
        "list_models_batch" => models::list_models_batch_rpc(host, input).await,
        "check_versions" | "update_harness" | "update_all_harnesses" | "dismiss_update"
        | "sync_stale_status" => dispatch_updates(host, method, input).await,
        "read_usage_limits" => usage::read_usage_limits_rpc(host, input).await,
        "prepare_endpoint" => crate::grant::prepare(host, input).await,
        _ => Err(unknown(services::ACP_REMOTE, method)),
    }
}

async fn dispatch_session<H: Host>(
    host: &H,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    match method {
        "run_external_turn" | "resume_external_turn" => {
            run_external_turn(host, decode(input)?, method == "resume_external_turn").await
        }
        "cancel_session" => cancel_session(host, decode(input)?).await,
        "delete_session" => delete_session(host, decode(input)?).await,
        "sleep_host" => sleep_host(host, decode(input)?).await,
        "check_health" => encode(&run_health_check(host).await?),
        _ => Err(unknown(services::ACP_REMOTE, method)),
    }
}

async fn dispatch_updates<H: Host>(
    host: &H,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    match method {
        "check_versions" => updates::check_versions_rpc(host, input).await,
        "update_harness" => {
            let req: AcpHarnessAuthReq = decode(input)?;
            encode(&updates::update_harness_rpc(host, &req.harness_id).await?)
        }
        "update_all_harnesses" => encode(&updates::update_all_harnesses_rpc(host).await?),
        "dismiss_update" => updates::dismiss_update_rpc(host, input).await,
        "sync_stale_status" => sync::sync_stale_status_rpc(host, input).await,
        _ => Err(unknown(services::ACP_REMOTE, method)),
    }
}

async fn dispatch_auth<H: Host>(
    host: &H,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    match method {
        "auth_status" => auth::auth_status(host, decode(input)?).await,
        "start_auth" => auth::start_auth(host, decode(input)?).await,
        "poll_auth" => auth::poll_auth(host, decode(input)?).await,
        "submit_auth" => auth::submit_auth(host, decode(input)?).await,
        "cancel_auth" => auth::cancel_auth(host, decode(input)?).await,
        "set_auth_key" => auth::set_auth_key(host, decode(input)?).await,
        "logout_auth" => auth::logout_auth(host, decode(input)?).await,
        "install_harness" => integrations::install_harness(host, decode(input)?).await,
        "list_integrations" => integrations::list_integrations(host, decode(input)?).await,
        "connect_integration_key" => {
            integrations::connect_integration_key(host, decode(input)?).await
        }
        "start_integration_oauth" => {
            integrations::start_integration_oauth(host, decode(input)?).await
        }
        "disconnect_integration" => {
            integrations::disconnect_integration(host, decode(input)?).await
        }
        _ => Err(unknown(services::ACP_REMOTE, method)),
    }
}

async fn dispatch_registry<H: Host>(
    host: &H,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    match method {
        "register_host" => register_host(host, decode(input)?).await,
        "unregister_host" => unregister_host(host, decode(input)?).await,
        "set_host_enabled" => set_host_enabled(host, decode(input)?).await,
        "register_harness" | "register_agent_harness" => register_harness(host, decode(input)?).await,
        "unregister_harness" => unregister_harness(host, decode(input)?).await,
        "list" => {
            let snapshot = build_snapshot(host).await?;
            let mut result = encode(&snapshot)?;
            if input["include_catalogs"] == true {
                let cfg = load_config(host).await?;
                result["fast_text_ready"] =
                    json!(updates::resolve_warm_endpoint_no_wake(host, &cfg).await.is_some());
                result["dismissed"] =
                    encode(&updates::load_dismissed_for_host(host, &snapshot.active_host_id).await)?;
                result["catalogs"] =
                    encode(&models::load_cached_for_host(host, &snapshot.active_host_id).await)?;
            }
            Ok(result)
        }
        "set_config" => set_config(host, decode(input)?).await,
        "set_mcp_base_url" => set_mcp_base_url(host, input).await,
        _ => Err(unknown(services::ACP_REMOTE, method)),
    }
}

async fn dispatch_ui<H: Host>(
    host: &H,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    match method {
        "render_ui" => {
            let snapshot = build_snapshot(host).await?;
            render_ui(&input, &snapshot)
        }
        "ui_action" => ui_action(host, decode(input)?).await,
        _ => Err(unknown(UI_SERVICE, method)),
    }
}

fn render_ui(input: &Value, snapshot: &ListAcpRemoteRes) -> Result<Value, HostError> {
    let slot = input
        .get("slot")
        .and_then(Value::as_str)
        .unwrap_or(SETTINGS_SLOT);
    if slot.starts_with("sidebar_footer") {
        return Ok(Value::Null);
    }
    let surface = UiSurface {
        id: "nacho.acp-remote.settings".to_owned(),
        plugin_id: ID.to_owned(),
        service: UI_SERVICE.to_owned(),
        priority: 100,
        root: ui::render_settings_page(snapshot),
    };
    encode(&surface)
}

async fn ui_action<H: Host>(host: &H, req: UiActionReq) -> Result<Value, HostError> {
    let res = match req.action_id.as_str() {
        "select_host" => action_select_host(host, &req.payload).await?,
        "set_idle_timeout" => action_set_idle_timeout(host, &req.payload).await?,
        "set_mcp_base_url" => action_set_mcp_base_url(host, &req.payload).await?,
        "set_static_field" => action_set_static_field(host, &req.payload).await?,
        "toggle_harness" => action_toggle_harness(host, &req.payload).await?,
        "toggle_mcp_only" => action_toggle_mcp_only(host, &req.payload).await?,
        "check_health" => action_check_health(host).await?,
        "check_versions" => action_check_versions(host, &req.payload).await?,
        "update_harness" => action_update_harness(host, &req.payload).await?,
        "update_all_harnesses" => action_update_all_harnesses(host).await?,
        "dismiss_update" => action_dismiss_update(host, &req.payload).await?,
        other => failed(format!("unsupported ACP action: {other}")),
    };
    encode(&res)
}

async fn register_host<H: Host>(host: &H, req: RegisterAcpHostReq) -> Result<Value, HostError> {
    let mut hosts = load_hosts(host).await?;
    let host_id = req.host.id.clone();
    let ready = req.host.readiness == AcpHostReadiness::Ready;
    hosts.insert(host_id.clone(), req.host);
    store::put(host, NAMESPACE, HOSTS_KEY, &hosts).await?;
    let mut cfg = load_config(host).await?;
    if ready
        && cfg.active_host_id == STATIC_HOST_ID
        && cfg.static_http.endpoint_url.trim().is_empty()
    {
        cfg.active_host_id = host_id;
        store::put(host, NAMESPACE, CONFIG_KEY, &cfg).await?;
    }
    sync_provider_preset(host, &cfg).await;
    emit_updated(host).await?;
    Ok(Value::Null)
}

async fn unregister_host<H: Host>(host: &H, req: UnregisterAcpHostReq) -> Result<Value, HostError> {
    let mut hosts = load_hosts(host).await?;
    hosts.remove(&req.id);
    store::put(host, NAMESPACE, HOSTS_KEY, &hosts).await?;
    let cfg = load_config(host).await?;
    sync_provider_preset(host, &cfg).await;
    emit_updated(host).await?;
    Ok(Value::Null)
}

async fn set_host_enabled<H: Host>(
    host: &H,
    req: SetAcpHostEnabledReq,
) -> Result<Value, HostError> {
    let mut cfg = load_config(host).await?;
    cfg.disabled_hosts.retain(|id| id != &req.host_id);
    if !req.enabled {
        cfg.disabled_hosts.push(req.host_id.clone());
        if cfg.active_host_id == req.host_id
            && let Some(alt) = find_enabled_ready_host(host, &cfg).await
        {
            cfg.active_host_id = alt;
        }
    }
    store::put(host, NAMESPACE, CONFIG_KEY, &cfg).await?;
    sync_provider_preset(host, &cfg).await;
    emit_updated(host).await?;
    Ok(Value::Null)
}

async fn find_enabled_ready_host<H: Host>(host: &H, cfg: &AcpRemoteConfig) -> Option<String> {
    let hosts = filtered_hosts(host).await.ok()?;
    if let Some(found) = hosts.values().find(|h| {
        h.readiness == AcpHostReadiness::Ready && !cfg.disabled_hosts.contains(&h.id)
    }) {
        return Some(found.id.clone());
    }
    if !cfg.static_http.endpoint_url.trim().is_empty()
        && !cfg.disabled_hosts.iter().any(|id| id == STATIC_HOST_ID)
    {
        return Some(STATIC_HOST_ID.to_owned());
    }
    None
}

async fn register_harness<H: Host>(
    host: &H,
    req: RegisterAcpHarnessReq,
) -> Result<Value, HostError> {
    let mut harnesses = load_harnesses(host).await?;
    harnesses.insert(req.harness.id.clone(), req.harness);
    store::put(host, NAMESPACE, HARNESSES_KEY, &harnesses).await?;
    let cfg = load_config(host).await?;
    sync_provider_preset(host, &cfg).await;
    emit_updated(host).await?;
    Ok(Value::Null)
}

async fn unregister_harness<H: Host>(
    host: &H,
    req: UnregisterAcpHarnessReq,
) -> Result<Value, HostError> {
    let mut harnesses = load_harnesses(host).await?;
    harnesses.remove(&req.id);
    store::put(host, NAMESPACE, HARNESSES_KEY, &harnesses).await?;
    if !cloud::selected(host).await.unwrap_or(false) {
        let _ = call_void(
            host,
            services::PROVIDERS,
            "unregister_provider",
            &json!({ "id": harness_provider_id(&req.id) }),
        )
        .await;
    }
    let cfg = load_config(host).await?;
    sync_provider_preset(host, &cfg).await;
    emit_updated(host).await?;
    Ok(Value::Null)
}

async fn set_config<H: Host>(host: &H, cfg: AcpRemoteConfig) -> Result<Value, HostError> {
    store::put(host, NAMESPACE, CONFIG_KEY, &cfg).await?;
    sync_provider_preset(host, &cfg).await;
    emit_updated(host).await?;
    Ok(Value::Null)
}

async fn set_mcp_base_url<H: Host>(host: &H, input: Value) -> Result<Value, HostError> {
    let mut cfg = load_config(host).await?;
    cfg.mcp_public_base_url = input
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    store::put(host, NAMESPACE, CONFIG_KEY, &cfg).await?;
    emit_updated(host).await?;
    Ok(Value::Null)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredExternalSession {
    harness_id: String,
    external_session_id: String,
}

fn selected_turn_model(harness: &AcpHarnessProfile, model: &str) -> Option<String> {
    let m = model.trim();
    (!m.is_empty() && m != harness.id && m != harness.label).then(|| m.to_owned())
}

fn ext_session_key(session_id: &str) -> String {
    format!("ext_session:{session_id}")
}

pub(crate) async fn remember_external_session_id<H: Host>(
    host: &H,
    session_id: &str,
    harness_id: &str,
    external_session_id: &str,
) {
    let trimmed = external_session_id.trim();
    if trimmed.is_empty() {
        return;
    }
    let rec = StoredExternalSession {
        harness_id: harness_id.to_owned(),
        external_session_id: trimmed.to_owned(),
    };
    let _ = store::put(host, NAMESPACE, &ext_session_key(session_id), &rec).await;
}

pub(crate) async fn set_turn_detail<H: Host>(host: &H, session_id: &str, detail: Option<&str>) {
    if session_id.trim().is_empty() {
        return;
    }
    let Ok(Some(mut status)) = store::get::<Value, _>(host, "loop_status", session_id).await else {
        return;
    };
    if status.get("running").and_then(Value::as_bool) != Some(true) {
        return;
    }
    status["external"] = json!(true);
    status["detail"] = json!(detail);
    let _ = store::put(host, "loop_status", session_id, &status).await;
    let _ = emit_updated(host).await;
}

async fn load_stored_ext_session<H: Host>(
    host: &H,
    key: &str,
    harness_id: &str,
    fresh: bool,
) -> Option<String> {
    if fresh {
        let _ = store::delete(host, NAMESPACE, key).await;
        return None;
    }
    store::get::<StoredExternalSession, _>(host, NAMESPACE, key)
        .await
        .ok()
        .flatten()
        .filter(|rec| rec.harness_id == harness_id)
        .map(|rec| rec.external_session_id)
}

async fn run_external_turn<H: Host>(
    host: &H,
    req: ExternalTurnReq,
    resume: bool,
) -> Result<Value, HostError> {
    let harness_key = req
        .model_config
        .provider
        .strip_prefix("acp:")
        .unwrap_or(req.model_config.model.as_str())
        .to_owned();
    let pending = if resume {
        Some(crate::operation::pending(host, &req).await?)
    } else {
        None
    };
    let mut grant = crate::grant::acquire(host, &req.session_id, Some(&harness_key)).await?;
    let initial_endpoint = grant.endpoint.clone();
    let result = run_granted_turn(host, req, &mut grant, pending, &harness_key).await;
    crate::grant::release(host, grant.ticket).await;
    result.map_err(|err| {
        let redacted = crate::grant::redact(&initial_endpoint, err);
        crate::grant::redact(&grant.endpoint, redacted)
    })
}

async fn prepare_turn_inputs<H: Host>(
    host: &H,
    req: &ExternalTurnReq,
    harness: &AcpHarnessProfile,
    cfg: &AcpRemoteConfig,
    meta: (&str, Option<&str>, &str),
) -> (Option<String>, Option<nacho_contracts::acp_remote::AcpMcpBinding>) {
    let (key, root_session_id, operation_id) = meta;
    let label = format!("Starting {}...", harness.label);
    let (_, ext_id, binding) = crate::host::join3(
        set_turn_detail(host, &req.session_id, Some(&label)),
        load_stored_ext_session(host, key, &harness.id, req.fresh),
        stream::mint_mcp_binding(
            host,
            cfg.mcp_public_base_url.as_deref(),
            &req.session_id,
            root_session_id,
            operation_id,
        ),
    )
    .await;
    (ext_id, binding)
}

async fn execute_granted_turn<H: Host>(
    host: &H,
    attach: bool,
    ctx: AttachResumeCtx<'_>,
    proxy_req: &mut AcpProxyTurnReq,
    receipt: crate::operation::Receipt,
) -> Result<stream::SseTurnOutcome, HostError> {
    if host
        .call(services::DECISIONS, "supports_questions", Value::Null)
        .await
        .is_ok_and(|value| value == true)
    {
        proxy_req.question_mode = nacho_contracts::acp_remote::AcpQuestionMode::Interactive;
    }
    let (active_receipt, turn_result) = if attach {
        resume_attached_turn(host, ctx, proxy_req, receipt).await
    } else {
        let mut turn = ProxyTurnExec {
            grant: ctx.grant,
            harness_key: ctx.harness_key,
            proxy_req,
            receipt: &receipt,
        };
        let outcome = invoke_proxy_turn_with_refresh(host, &mut turn).await;
        (receipt, outcome)
    };
    if turn_result
        .as_ref()
        .is_ok_and(stream::SseTurnOutcome::paused)
    {
        active_receipt
            .finish_paused(host, &proxy_req.session_id)
            .await;
    } else if !active_receipt.is_paused() {
        active_receipt
            .finish(
                host,
                &proxy_req.session_id,
                turn_result.as_ref().is_ok_and(|res| res.stop.is_none()),
            )
            .await;
    }
    turn_result
}

async fn run_granted_turn<H: Host>(
    host: &H,
    req: ExternalTurnReq,
    grant: &mut crate::grant::Grant,
    pending: Option<crate::operation::Receipt>,
    harness_key: &str,
) -> Result<Value, HostError> {
    let cfg = grant.config();
    let harness = grant
        .harness
        .clone()
        .ok_or_else(|| HostError::new("acp_harness", "Missing selected harness"))?;
    let (receipt, attach) = crate::operation::claim(host, &req, grant, pending).await?;
    let selected_model = selected_turn_model(&harness, &req.model_config.model);
    let key = ext_session_key(&req.session_id);
    let root_session_id = grant.mcp_root_session_id().map(str::to_owned);
    let (stored_ext_id, mcp) = if attach {
        (None, None)
    } else {
        prepare_turn_inputs(
            host,
            &req,
            &harness,
            &cfg,
            (&key, root_session_id.as_deref(), &receipt.operation_id),
        )
        .await
    };
    let harness_id = harness.id.clone();
    let mut proxy_req = build_proxy_turn_req(
        req,
        harness,
        &cfg,
        stored_ext_id,
        ProxyTurnMeta {
            mcp,
            selected_model,
            catalog: grant.catalog.clone(),
        },
    );
    let ctx = AttachResumeCtx {
        grant,
        cfg: &cfg,
        harness_key,
        session_key: &key,
        root_session_id: root_session_id.as_deref(),
    };
    let turn_result = execute_granted_turn(host, attach, ctx, &mut proxy_req, receipt).await;
    finalize_external_turn(
        host,
        &cfg,
        TurnFinalizeCtx {
            endpoint: &grant.endpoint,
            harness_id: &harness_id,
            session_key: &key,
        },
        turn_result,
    )
    .await
}

struct AttachResumeCtx<'a> {
    grant: &'a mut crate::grant::Grant,
    cfg: &'a AcpRemoteConfig,
    harness_key: &'a str,
    session_key: &'a str,
    root_session_id: Option<&'a str>,
}

struct ProxyTurnExec<'a> {
    grant: &'a mut crate::grant::Grant,
    harness_key: &'a str,
    proxy_req: &'a AcpProxyTurnReq,
    receipt: &'a crate::operation::Receipt,
}

async fn resume_attached_turn<H: Host>(
    host: &H,
    ctx: AttachResumeCtx<'_>,
    proxy_req: &mut AcpProxyTurnReq,
    receipt: crate::operation::Receipt,
) -> (
    crate::operation::Receipt,
    Result<stream::SseTurnOutcome, HostError>,
) {
    if !receipt.is_paused() {
        let recovered = {
            let mut turn = ProxyTurnExec {
                grant: ctx.grant,
                harness_key: ctx.harness_key,
                proxy_req,
                receipt: &receipt,
            };
            recover_with_refresh(host, &mut turn).await
        };
        let Err(err) = recovered else {
            return (receipt, recovered);
        };
        if err.code != "acp_host_interrupted"
            || (proxy_req.prompt.trim().is_empty() && proxy_req.audio.is_empty())
        {
            return (receipt, Err(err));
        }
    }
    if let Err(cancel_err) = check_cancelled(host, &proxy_req.session_id).await {
        return (receipt, Err(cancel_err));
    }
    let next_receipt =
        match crate::operation::claim_continuation(host, proxy_req, ctx.grant, &receipt).await {
            Ok(next) => next,
            Err(claim_err) => return (receipt, Err(claim_err)),
        };
    let ext_id = load_stored_ext_session(host, ctx.session_key, &proxy_req.harness.id, false).await;
    let mcp = stream::mint_mcp_binding(
        host,
        ctx.cfg.mcp_public_base_url.as_deref(),
        &proxy_req.session_id,
        ctx.root_session_id,
        &next_receipt.operation_id,
    )
    .await;
    proxy_req.external_session_id = ext_id;
    proxy_req.mcp = mcp;
    set_turn_detail(host, &proxy_req.session_id, Some("Resuming agent session...")).await;
    let mut turn = ProxyTurnExec {
        grant: ctx.grant,
        harness_key: ctx.harness_key,
        proxy_req,
        receipt: &next_receipt,
    };
    let outcome = invoke_proxy_turn_with_refresh(host, &mut turn).await;
    (next_receipt, outcome)
}

fn is_recoverable_infra_error(err: &HostError) -> bool {
    if matches!(
        err.code.as_str(),
        "acp_remote_turn" | "cancelled" | "acp_harness" | "operation_superseded"
    ) {
        return false;
    }
    if matches!(
        err.code.as_str(),
        "http_timeout"
            | "http"
            | "network"
            | "network_error"
            | "transport"
            | "acp_stream_incomplete"
            | "acp_host_interrupted"
            | "sandbox_unavailable"
            | "sandbox_rate_limited"
    ) || err.code.ends_with("_ready_timeout")
        || err.code.ends_with("_unresponsive")
        || err.code.ends_with("_not_ready")
        || err.code.ends_with("_stopping")
    {
        return true;
    }
    err.code == "acp_proxy_http"
        && [
            "HTTP 429", "HTTP 502", "HTTP 503", "HTTP 504", "HTTP 520", "HTTP 522", "HTTP 524",
        ]
        .iter()
        .any(|needle| err.message.contains(needle))
}

async fn refresh_grant_endpoint<H: Host>(
    host: &H,
    turn: &mut ProxyTurnExec<'_>,
) -> Result<(), HostError> {
    let sid = &turn.proxy_req.session_id;
    crate::grant::release(host, turn.grant.ticket.take()).await;
    let refreshed = crate::grant::acquire_refreshed(host, sid, Some(turn.harness_key)).await?;
    turn.grant.ticket = refreshed.ticket;
    turn.grant.endpoint = refreshed.endpoint;
    turn.grant.expires_at_ms = refreshed.expires_at_ms;
    turn.receipt.refresh_route(turn.grant);
    Ok(())
}

async fn recover_with_refresh<H: Host>(
    host: &H,
    turn: &mut ProxyTurnExec<'_>,
) -> Result<stream::SseTurnOutcome, HostError> {
    match turn
        .receipt
        .recover(host, &turn.grant.endpoint, turn.proxy_req)
        .await
    {
        Err(err)
            if turn.grant.endpoint.ephemeral
                && is_recoverable_infra_error(&err)
                && err.code != "acp_host_interrupted" =>
        {
            if refresh_grant_endpoint(host, turn).await.is_err() {
                return Err(err);
            }
            turn.receipt
                .recover(host, &turn.grant.endpoint, turn.proxy_req)
                .await
        }
        other => other,
    }
}

struct TurnFinalizeCtx<'a> {
    endpoint: &'a AcpHostEndpoint,
    harness_id: &'a str,
    session_key: &'a str,
}

async fn finalize_external_turn<H: Host>(
    host: &H,
    cfg: &AcpRemoteConfig,
    ctx: TurnFinalizeCtx<'_>,
    turn_result: Result<stream::SseTurnOutcome, HostError>,
) -> Result<Value, HostError> {
    match turn_result {
        Ok(outcome) => {
            if auth::looks_like_turn_answer_auth_error(&outcome.answer)
                || outcome
                    .stop
                    .as_ref()
                    .is_some_and(|s| auth::looks_like_auth_error(&s.message))
            {
                auth::mark_session_expired(host, cfg, &ctx.endpoint.host_id, ctx.harness_id).await;
            }
            if let Some(ext_id) = outcome.external_session_id {
                let rec = StoredExternalSession {
                    harness_id: ctx.harness_id.to_owned(),
                    external_session_id: ext_id,
                };
                let _ = store::put(host, NAMESPACE, ctx.session_key, &rec).await;
            }
            updates::maybe_schedule_piggyback(host, ctx.endpoint, Some(ctx.harness_id)).await;
            let mut response = encode(&ExternalTurnRes {
                stop: outcome.stop,
                answer: outcome.answer,
                prompt_tokens: outcome.prompt_tokens,
                context_window: outcome.context_window,
            })?;
            if response["stop"]["reason"] == "paused_for_update" {
                response["stop"]["detail"] = json!("Paused for runtime update");
            }
            Ok(response)
        }
        Err(err) => {
            if err.code != "acp_proxy_http" && auth::looks_like_auth_error(&err.message) {
                auth::mark_session_expired(host, cfg, &ctx.endpoint.host_id, ctx.harness_id).await;
            }
            updates::maybe_schedule_piggyback(host, ctx.endpoint, Some(ctx.harness_id)).await;
            Err(err)
        }
    }
}

struct ProxyTurnMeta {
    mcp: Option<nacho_contracts::acp_remote::AcpMcpBinding>,
    selected_model: Option<String>,
    catalog: Option<AcpDiscoveredCatalog>,
}

fn build_proxy_turn_req(
    req: ExternalTurnReq,
    harness: AcpHarnessProfile,
    cfg: &AcpRemoteConfig,
    external_session_id: Option<String>,
    meta: ProxyTurnMeta,
) -> AcpProxyTurnReq {
    let harness_mode_config_id = harness.launch.mode_config_id.clone();
    let permission_mode = match &harness.launch.agent_only {
        Some(policy) => req.model_config.permission_mode
            .filter(|mode| harness.launch.permission_modes.contains_key(mode))
            .unwrap_or(policy.default_permission_mode),
        None => req.model_config.permission_mode.unwrap_or_default(),
    };
    let cat = meta.catalog.as_ref();
    let system_prompt = enrich_system_prompt(
        req.system_prompt,
        meta.mcp.as_ref(),
        &harness,
        req.fresh,
    );
    AcpProxyTurnReq {
        question_mode: Default::default(),
        session_id: req.session_id,
        turn_id: req.turn_id,
        prompt: req.prompt,
        audio: req.audio,
        images: req.images,
        system_prompt,
        fresh: req.fresh,
        ephemeral: false,
        external_session_id,
        harness,
        mcp: meta.mcp,
        idle_timeout_secs: cfg.idle_timeout_secs,
        service_tier: models::selected_tier(cat, &req.model_config),
        model: meta.selected_model,
        reasoning_effort: req.model_config.reasoning_effort,
        reasoning_effort_value: req.model_config.reasoning_effort_value,
        model_config_id: cat.and_then(|c| c.model_config_id.clone()),
        thought_config_id: cat.and_then(|c| c.thought_config_id.clone()),
        permission_mode,
        mode_config_id: cat
            .and_then(|c| c.mode_config_id.clone())
            .or(harness_mode_config_id),
        available_modes: cat.map(|c| c.available_modes.clone()).unwrap_or_default(),
    }
}

fn enrich_system_prompt(
    base: Option<String>,
    mcp: Option<&nacho_contracts::acp_remote::AcpMcpBinding>,
    harness: &AcpHarnessProfile,
    fresh: bool,
) -> Option<String> {
    if !fresh {
        return base;
    }
    let Some(binding) = mcp else {
        return base;
    };
    let mut hints = Vec::new();
    if harness.launch.agent_only.is_some() {
        hints.push(format!(
            "The project workspace is on the `{}` MCP server. The agent's working directory on this host is separate scratch space.",
            binding.server_name
        ));
    } else if harness.disable_default_tools {
        hints.push(format!(
            "Workspace files and commands live in the `{}` MCP server (tools like read_file, edit_file, write_file, run_command). Use `run_command` with ls, find, grep, rg, cat, and other shell commands to inspect the workspace. Always call those `{}` MCP tools directly instead of built-in local shell or filesystem tools.",
            binding.server_name, binding.server_name
        ));
    }
    hints.push(format!(
        "Cross-harness subagent tools live in the `{}` MCP server: call `orchestrator_capabilities` once to inspect connected harnesses, models, reasoning levels, and runtimes, then use `delegate_task` (with optional `provider_id`, `model`, `reasoning_effort`, and `isolation: \"shared\" | \"worktree\" | \"sandbox\"`), `task_status`, and `task_cancel`. Delegation is always asynchronous. Continue independent work; Nacho delivers results automatically. To pause for a child, explicitly call `wait_thread` with its `child_session_id` as `thread_id`.",
        binding.server_name
    ));
    let hint = hints.join("\n\n");
    match base.filter(|s| !s.trim().is_empty()) {
        Some(existing) => Some(format!("{existing}\n\n{hint}")),
        None => Some(hint),
    }
}

enum ProxyStreamError {
    PreFirstByte(HostError),
    Other(HostError),
}

impl ProxyStreamError {
    fn into_host_error(self) -> HostError {
        match self {
            Self::PreFirstByte(err) | Self::Other(err) => err,
        }
    }
}

fn is_stream_body_error(lower: &str) -> bool {
    [
        "body",
        "stalled",
        "sse stream",
        "stream body",
        "stream closed",
        "stream reset",
        "stream error",
        "stream timed out",
        "chunk",
        "eof",
        "incomplete message",
        "decoding",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn is_pre_first_byte_transport_error(err: &HostError) -> bool {
    let lower = err.message.to_ascii_lowercase();
    if is_stream_body_error(&lower) {
        return false;
    }
    match err.code.as_str() {
        "network" | "network_error" | "transport" => true,
        "http_timeout" => true,
        "http" => [
            "error sending request",
            "connection refused",
            "connection reset",
            "connect error",
            "tcp connect",
            "failed to connect",
            "dns",
            "unreachable",
            "failed to fetch",
            "network connection lost",
            "tls",
            "handshake",
        ]
        .iter()
        .any(|needle| lower.contains(needle)),
        _ => false,
    }
}

async fn check_cancelled(host: &impl Host, session_id: &str) -> Result<(), HostError> {
    if store::get::<bool, _>(host, "loop_cancel", session_id).await? == Some(true) {
        return Err(HostError::new(
            "cancelled",
            "Turn cancelled before dispatch",
        ));
    }
    Ok(())
}

fn turn_path(req: &AcpProxyTurnReq) -> &'static str {
    if req.harness.launch.agent_only.is_some() {
        "/v1/agent-sessions/stream"
    } else {
        "/v1/turns/stream"
    }
}

async fn invoke_proxy_turn_with_refresh<H: Host>(
    host: &H,
    turn: &mut ProxyTurnExec<'_>,
) -> Result<stream::SseTurnOutcome, HostError> {
    check_cancelled(host, &turn.proxy_req.session_id).await?;
    let mut payload = encode(turn.proxy_req)?;
    payload["operation_id"] = json!(turn.receipt.operation_id);
    payload["replay_events"] = json!(true);
    let body = payload.to_string();
    let response = proxy_stream_detail(
        host,
        &turn.grant.endpoint,
        &turn.proxy_req.session_id,
        turn_path(turn.proxy_req),
        Some(body.clone()),
    )
    .await;
    match response {
        Ok(resp_body) => {
            let parsed = parse_turn(host, &turn.grant.endpoint, turn.proxy_req, &resp_body).await;
            recover_on_stream_err(host, turn, parsed).await
        }
        Err(ProxyStreamError::PreFirstByte(_)) if turn.grant.endpoint.ephemeral => {
            refresh_grant_endpoint(host, turn).await?;
            invoke_proxy_turn_once(host, turn, body).await
        }
        Err(err) => recover_on_stream_err(host, turn, Err(err.into_host_error())).await,
    }
}

async fn invoke_proxy_turn_once<H: Host>(
    host: &H,
    turn: &mut ProxyTurnExec<'_>,
    body: String,
) -> Result<stream::SseTurnOutcome, HostError> {
    check_cancelled(host, &turn.proxy_req.session_id).await?;
    let response = proxy_stream_detail(
        host,
        &turn.grant.endpoint,
        &turn.proxy_req.session_id,
        turn_path(turn.proxy_req),
        Some(body),
    )
    .await
    .map_err(ProxyStreamError::into_host_error);
    let result = match response {
        Ok(resp_body) => parse_turn(host, &turn.grant.endpoint, turn.proxy_req, &resp_body).await,
        Err(err) => Err(err),
    };
    recover_on_stream_err(host, turn, result).await
}

async fn recover_on_stream_err<H: Host>(
    host: &H,
    turn: &mut ProxyTurnExec<'_>,
    result: Result<stream::SseTurnOutcome, HostError>,
) -> Result<stream::SseTurnOutcome, HostError> {
    match result {
        Err(err) if err.code != "acp_remote_turn" => {
            match turn
                .receipt
                .recover(host, &turn.grant.endpoint, turn.proxy_req)
                .await
            {
                Err(recovery)
                    if recovery.code == "acp_remote_turn"
                        || recovery.code == "acp_host_interrupted"
                        || (err.code == "acp_stream_incomplete"
                            && is_recoverable_infra_error(&recovery)) =>
                {
                    Err(recovery)
                }
                Err(_) => Err(err),
                Ok(recovered) => Ok(recovered),
            }
        }
        other => other,
    }
}

pub(crate) async fn parse_turn<H: Host>(
    host: &H,
    endpoint: &AcpHostEndpoint,
    proxy_req: &AcpProxyTurnReq,
    body: &str,
) -> Result<stream::SseTurnOutcome, HostError> {
    let ctx = stream::SseContext {
        session_id: &proxy_req.session_id,
        turn_id: proxy_req.turn_id,
        host_id: &endpoint.host_id,
        harness_id: &proxy_req.harness.id,
        harness_label: &proxy_req.harness.label,
        model: proxy_req.model.as_deref().unwrap_or(""),
        resumed: proxy_req.external_session_id.as_deref(),
    };
    stream::parse_and_emit_sse(host, &ctx, body).await
}

pub(crate) async fn proxy_stream<H: Host>(
    host: &H,
    endpoint: &AcpHostEndpoint,
    session: &str,
    path: &str,
    body: Option<String>,
) -> Result<String, HostError> {
    proxy_stream_detail(host, endpoint, session, path, body)
        .await
        .map_err(ProxyStreamError::into_host_error)
}

async fn proxy_stream_detail<H: Host>(
    host: &H,
    endpoint: &AcpHostEndpoint,
    session: &str,
    path: &str,
    body: Option<String>,
) -> Result<String, ProxyStreamError> {
    let url = append_url_path(&endpoint.endpoint_url, path);
    let method = if body.is_some() { "POST" } else { "GET" };
    let mut headers = endpoint.headers.clone();
    headers.insert("content-type".to_owned(), "application/json".to_owned());
    headers.insert("accept".to_owned(), "text/event-stream".to_owned());
    let stream_req = HttpStreamReq {
        method: method.to_owned(),
        url,
        headers,
        body,
        session_id: session.to_owned(),
        protocol: "acp-proxy".to_owned(),
        delta_extractor: Some(acp_delta_extractor()),
    };
    let resp: HttpResponse = call_json(host, services::HTTP, "request_stream", &stream_req)
        .await
        .map_err(classify_stream_transport_error)?;
    if resp.status >= 400 {
        let snippet: String = resp.body.trim().chars().take(240).collect();
        let err = HostError::new(
            "acp_proxy_http",
            format!("ACP proxy returned HTTP {}: {snippet}", resp.status),
        );
        return if auth::is_retryable_http_status(resp.status) {
            Err(ProxyStreamError::PreFirstByte(err))
        } else {
            Err(ProxyStreamError::Other(err))
        };
    }
    Ok(resp.body)
}

fn classify_stream_transport_error(err: HostError) -> ProxyStreamError {
    if is_pre_first_byte_transport_error(&err) {
        ProxyStreamError::PreFirstByte(err)
    } else {
        ProxyStreamError::Other(err)
    }
}

fn acp_delta_extractor() -> SseDeltaExtractor {
    SseDeltaExtractor::Pointer {
        matches: vec![SseMatchClause {
            pointer: "/type".to_owned(),
            equals: "delta".to_owned(),
        }],
        pointer: "/text".to_owned(),
    }
}

#[derive(Deserialize)]
struct CancelSession {
    session_id: String,
    turn_id: Option<u64>,
}

async fn steer_external_turn(
    host: &impl Host,
    input: nacho_contracts::agent::ExternalSteerReq,
) -> Result<Value, HostError> {
    let sid = &input.session_id;
    let Some(turn) = crate::operation::active_turn(host, sid)
        .await
        .filter(|turn| turn.turn_id == input.turn_id)
    else {
        return Ok(json!({"accepted":false}));
    };
    let cached = turn.endpoint();
    if let Some(endpoint) = &cached {
        match post_steer(host, endpoint, &input).await {
            Err(err) if err.code == "steer_unauthorized" => {}
            result => return result.map_err(|err| crate::grant::redact(endpoint, err)),
        }
    }
    let grant = if cached.is_some() {
        crate::grant::acquire_refreshed(host, sid, None).await
    } else {
        crate::grant::acquire(host, sid, None).await
    };
    let Ok(grant) = grant else {
        return Ok(json!({"accepted":false}));
    };
    let result = post_steer(host, &grant.endpoint, &input).await;
    crate::grant::release(host, grant.ticket).await;
    result.map_err(|err| crate::grant::redact(&grant.endpoint, err))
}

async fn post_steer(
    host: &impl Host,
    endpoint: &AcpHostEndpoint,
    input: &nacho_contracts::agent::ExternalSteerReq,
) -> Result<Value, HostError> {
    let sid = &input.session_id;
    let mut headers = endpoint.headers.clone();
    headers.insert("content-type".into(), "application/json".into());
    let request = HttpRequest {
        method: "POST".into(),
        url: append_url_path(&endpoint.endpoint_url, &format!("/v1/sessions/{sid}/steer")),
        headers,
        body: Some(encode(input)?.to_string()),
        timeout_ms: Some(15_000),
    };
    let res: HttpResponse = call_json(host, services::HTTP, "request", &request).await?;
    if matches!(res.status, 404 | 405) {
        return Ok(json!({"accepted":false}));
    }
    if res.status == 401 {
        return Err(HostError::new("steer_unauthorized", "Steering returned HTTP 401"));
    }
    if res.status != 200 {
        return Err(HostError::new(
            "steering",
            format!("Steering returned HTTP {}", res.status),
        ));
    }
    serde_json::from_str(&res.body).map_err(|e| HostError::new("steering", e.to_string()))
}

async fn cancel_session<H: Host>(host: &H, req: CancelSession) -> Result<Value, HostError> {
    let cfg = load_config(host).await?;
    let endpoint = resolve_active_endpoint(host, &cfg, Some(&req.session_id)).await?;
    post_cancel(host, req, endpoint).await;
    Ok(Value::Null)
}

async fn post_cancel(host: &impl Host, req: CancelSession, endpoint: AcpHostEndpoint) {
    let url = append_url_path(
        &endpoint.endpoint_url,
        &format!("/v1/sessions/{}/cancel", req.session_id),
    );
    let mut headers = endpoint.headers;
    if let Some(turn_id) = req.turn_id {
        headers.insert("x-nacho-turn-id".to_owned(), turn_id.to_string());
    }
    let http_req = HttpRequest {
        method: "POST".to_owned(),
        url,
        headers,
        body: Some("{}".to_owned()),
        timeout_ms: Some(3_000),
    };
    let _ = call_json::<_, _, HttpResponse>(host, services::HTTP, "request", &http_req).await;
}

async fn delete_session<H: Host>(host: &H, req: AcpSessionReq) -> Result<Value, HostError> {
    let key = ext_session_key(&req.session_id);
    let stored: Option<StoredExternalSession> = store::get(host, NAMESPACE, &key).await?;
    let grant = crate::grant::acquire(
        host,
        &req.session_id,
        stored.as_ref().map(|s| s.harness_id.as_str()),
    )
    .await?;
    let endpoint = grant.endpoint;
    let harness = grant.harness;
    let delete_req = AcpProxyDeleteReq {
        external_session_id: stored.map(|rec| rec.external_session_id),
        harness,
    };
    let mut headers = endpoint.headers;
    headers.insert("content-type".to_owned(), "application/json".to_owned());
    let url = append_url_path(
        &endpoint.endpoint_url,
        &format!("/v1/sessions/{}/delete", req.session_id),
    );
    let http_req = HttpRequest {
        method: "POST".to_owned(),
        url,
        headers,
        body: serde_json::to_string(&delete_req).ok(),
        timeout_ms: Some(15_000),
    };
    let _ = call_json::<_, _, HttpResponse>(host, services::HTTP, "request", &http_req).await;
    crate::grant::release(host, grant.ticket).await;
    store::delete(host, NAMESPACE, &key).await?;
    Ok(Value::Null)
}

async fn sleep_host<H: Host>(host: &H, req: AcpSessionReq) -> Result<Value, HostError> {
    let cfg = load_config(host).await?;
    if cfg.active_host_id == STATIC_HOST_ID {
        return Ok(Value::Null);
    }
    let hosts = filtered_hosts(host).await?;
    if let Some(desc) = hosts.get(&cfg.active_host_id) {
        host.call(&desc.service, "sleep", encode(&req)?).await?;
        sync_provider_preset(host, &cfg).await;
    }
    Ok(Value::Null)
}

async fn run_health_check<H: Host>(host: &H) -> Result<AcpHostStatusRes, HostError> {
    let cfg = load_config(host).await?;
    let endpoint = resolve_active_endpoint(host, &cfg, None).await?;
    let harnesses = effective_harnesses(host, &cfg).await?;
    let bins: Vec<&str> = harnesses.iter().map(|h| h.command.as_str()).collect();
    let suffix = if bins.is_empty() {
        "/health".to_owned()
    } else {
        format!("/health?bins={}", bins.join(","))
    };
    let endpoint_for_check = endpoint.clone();
    let url = append_url_path(&endpoint.endpoint_url, &suffix);
    let http_req = HttpRequest {
        method: "GET".to_owned(),
        url,
        headers: endpoint.headers,
        body: None,
        timeout_ms: Some(15_000),
    };
    let resp: HttpResponse = call_json(host, services::HTTP, "request", &http_req).await?;
    if resp.status >= 400 {
        return Err(HostError::new(
            "acp_health",
            format!("ACP proxy health check returned HTTP {}", resp.status),
        ));
    }
    updates::maybe_schedule_piggyback(host, &endpoint_for_check, None).await;
    let parsed: Value = serde_json::from_str(&resp.body).unwrap_or(Value::Null);
    let detected: Vec<String> = parsed
        .get("detected_harnesses")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    Ok(AcpHostStatusRes {
        host_id: endpoint.host_id,
        state: "healthy".to_owned(),
        endpoint_url: Some(endpoint.endpoint_url),
        detected_harnesses: detected,
        detail: parsed
            .get("version")
            .and_then(Value::as_str)
            .map(|v| format!("nacho-acp-proxy v{v}")),
    })
}

pub(crate) async fn resolve_active_endpoint<H: Host>(
    host: &H,
    cfg: &AcpRemoteConfig,
    session_id: Option<&str>,
) -> Result<AcpHostEndpoint, HostError> {
    resolve_active_endpoint_opt(host, cfg, session_id, false).await
}

pub(crate) async fn resolve_active_endpoint_opt<H: Host>(
    host: &H,
    cfg: &AcpRemoteConfig,
    session_id: Option<&str>,
    force_refresh: bool,
) -> Result<AcpHostEndpoint, HostError> {
    if cfg.disabled_hosts.contains(&cfg.active_host_id) {
        return Err(HostError::new(
            "acp_host_paused",
            "Active agent host is paused. Enable it in Settings -> Agents.",
        ));
    }
    if cfg.active_host_id == STATIC_HOST_ID {
        let url = cfg.static_http.endpoint_url.trim();
        if url.is_empty() {
            return Err(HostError::new(
                "acp_unconfigured",
                "Configure an ACP proxy URL or select an on-demand ACP host in Settings -> ACP Agents.",
            ));
        }
        let mut headers = cfg.static_http.extra_headers.clone();
        if !cfg.static_http.bearer_token.trim().is_empty() {
            headers.insert(
                "authorization".to_owned(),
                format!("Bearer {}", cfg.static_http.bearer_token.trim()),
            );
        }
        return Ok(AcpHostEndpoint {
            host_id: STATIC_HOST_ID.to_owned(),
            endpoint_url: url.to_owned(),
            headers,
            ephemeral: false,
        });
    }
    let hosts = filtered_hosts(host).await?;
    let desc = hosts.get(&cfg.active_host_id).ok_or_else(|| {
        HostError::new(
            "acp_host_missing",
            format!("Active ACP host `{}` is not registered.", cfg.active_host_id),
        )
    })?;
    let req = EnsureAcpEndpointReq {
        session_id: session_id.unwrap_or_default().to_owned(),
        idle_timeout_secs: cfg.idle_timeout_secs,
        force_refresh,
    };
    call_json(host, &desc.service, "ensure_endpoint", &req).await
}

async fn action_select_host<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(host_id) = payload.get("host_id").and_then(Value::as_str) else {
        return Ok(failed("Missing host_id".to_owned()));
    };
    let mut cfg = load_config(host).await?;
    cfg.active_host_id = host_id.to_owned();
    store::put(host, NAMESPACE, CONFIG_KEY, &cfg).await?;
    sync_provider_preset(host, &cfg).await;
    emit_updated(host).await?;
    Ok(ok_res(Some(format!("Active ACP host set to {host_id}"))))
}

async fn action_set_idle_timeout<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let secs = payload
        .get("idle_timeout_secs")
        .and_then(Value::as_u64)
        .unwrap_or(60)
        .clamp(60, 86_400);
    let mut cfg = load_config(host).await?;
    cfg.idle_timeout_secs = secs;
    store::put(host, NAMESPACE, CONFIG_KEY, &cfg).await?;
    emit_updated(host).await?;
    Ok(ok_res(Some(format!("ACP idle timeout set to {}m", secs / 60))))
}

async fn action_set_mcp_base_url<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let mut cfg = load_config(host).await?;
    cfg.mcp_public_base_url = extract_field(payload, "acp-field-mcp-base", "url");
    store::put(host, NAMESPACE, CONFIG_KEY, &cfg).await?;
    emit_updated(host).await?;
    Ok(ok_res(Some("Saved MCP callback URL".to_owned())))
}

async fn action_set_static_field<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let field = payload
        .get("field")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let field_id = format!("acp-field-{STATIC_HOST_ID}-{field}");
    let val = extract_field(payload, &field_id, field).unwrap_or_default();
    let mut cfg = load_config(host).await?;
    match field {
        "endpoint_url" => cfg.static_http.endpoint_url = val,
        "bearer_token" => cfg.static_http.bearer_token = val,
        "access_client_id" => update_header(&mut cfg.static_http.extra_headers, ACCESS_ID_HEADER, val),
        "access_client_secret" => {
            update_header(&mut cfg.static_http.extra_headers, ACCESS_SECRET_HEADER, val);
        }
        other => return Ok(failed(format!("Unknown static field: {other}"))),
    }
    store::put(host, NAMESPACE, CONFIG_KEY, &cfg).await?;
    sync_provider_preset(host, &cfg).await;
    emit_updated(host).await?;
    Ok(ok_res(Some("Saved ACP endpoint setting".to_owned())))
}

async fn action_toggle_harness<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(id) = payload.get("harness_id").and_then(Value::as_str) else {
        return Ok(failed("Missing harness_id".to_owned()));
    };
    let enabled = payload
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let mut cfg = load_config(host).await?;
    if enabled {
        cfg.disabled_harnesses.retain(|item| item != id);
    } else if !cfg.disabled_harnesses.iter().any(|item| item == id) {
        cfg.disabled_harnesses.push(id.to_owned());
    }
    if let Some(h) = cfg.custom_harnesses.iter_mut().find(|h| h.id == id) {
        h.enabled = enabled;
    }
    store::put(host, NAMESPACE, CONFIG_KEY, &cfg).await?;
    sync_provider_preset(host, &cfg).await;
    emit_updated(host).await?;
    Ok(ok_res(None))
}

async fn action_toggle_mcp_only<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(id) = payload.get("harness_id").and_then(Value::as_str) else {
        return Ok(failed("Missing harness_id".to_owned()));
    };
    let mut cfg = load_config(host).await?;
    if find_harness(host, &cfg, id).await?.launch.agent_only.is_some() {
        return Ok(failed("This agent requires its native tools".to_owned()));
    }
    let flag = payload
        .get("disable_default_tools")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let mut harnesses = load_harnesses(host).await?;
    if let Some(h) = harnesses.get_mut(id) {
        h.disable_default_tools = flag;
        store::put(host, NAMESPACE, HARNESSES_KEY, &harnesses).await?;
    }
    if let Some(h) = cfg.custom_harnesses.iter_mut().find(|h| h.id == id) {
        h.disable_default_tools = flag;
        store::put(host, NAMESPACE, CONFIG_KEY, &cfg).await?;
    }
    emit_updated(host).await?;
    Ok(ok_res(None))
}

async fn action_check_health<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    match run_health_check(host).await {
        Ok(res) => {
            let list = if res.detected_harnesses.is_empty() {
                "none detected".to_owned()
            } else {
                res.detected_harnesses.join(", ")
            };
            Ok(ok_res(Some(format!(
                "ACP proxy healthy ({}) · harnesses: {list}",
                res.host_id
            ))))
        }
        Err(err) => Ok(failed(err.message)),
    }
}

async fn action_check_versions<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let req = AcpCheckVersionsReq {
        force: payload
            .get("force")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        harness_id: payload
            .get("harness_id")
            .and_then(Value::as_str)
            .map(str::to_owned),
    };
    match updates::check_versions(host, &req).await {
        Ok(statuses) => {
            let outdated = statuses.iter().filter(|s| s.update_available).count();
            let msg = match outdated {
                0 => "All installed CLIs are up to date".to_owned(),
                1 => "1 CLI update available".to_owned(),
                n => format!("{n} CLI updates available"),
            };
            Ok(ok_res(Some(msg)))
        }
        Err(err) => Ok(failed(err.message)),
    }
}

async fn action_update_harness<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(id) = payload.get("harness_id").and_then(Value::as_str) else {
        return Ok(failed("Missing harness_id".to_owned()));
    };
    match updates::update_harness_rpc(host, id).await {
        Ok(status) => match status.phase {
            AcpUpdatePhase::Failed => Ok(failed(
                status.message.unwrap_or_else(|| "Update failed".to_owned()),
            )),
            _ => Ok(ok_res(status.message)),
        },
        Err(err) => Ok(failed(err.message)),
    }
}

async fn action_update_all_harnesses<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    match updates::update_all_harnesses_rpc(host).await {
        Ok(results) => {
            let failed_count = results
                .iter()
                .filter(|s| s.phase == AcpUpdatePhase::Failed)
                .count();
            if failed_count > 0 {
                Ok(failed(format!("{failed_count} CLI update(s) failed")))
            } else {
                Ok(ok_res(Some("CLI updates complete".to_owned())))
            }
        }
        Err(err) => Ok(failed(err.message)),
    }
}

async fn action_dismiss_update<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let req = AcpDismissUpdateReq {
        harness_id: payload
            .get("harness_id")
            .and_then(Value::as_str)
            .map(str::to_owned),
        latest_version: payload
            .get("latest_version")
            .and_then(Value::as_str)
            .map(str::to_owned),
    };
    updates::dismiss_update(host, &req).await?;
    Ok(ok_res(None))
}

async fn build_snapshot<H: Host>(host: &H) -> Result<ListAcpRemoteRes, HostError> {
    let cfg = load_config(host).await?;
    let mut hosts: Vec<AcpHostDescriptor> = filtered_hosts(host)
        .await?
        .into_values()
        .map(|mut desc| {
            desc.enabled = !cfg.disabled_hosts.contains(&desc.id);
            desc
        })
        .collect();
    hosts.push(static_http_descriptor(&cfg));
    hosts.sort_by(order_host);
    let harnesses = effective_harnesses(host, &cfg).await?;
    let auth_statuses = auth::load_cached_statuses(host, &cfg.active_host_id).await;
    let harness_integrations =
        integrations::load_cached_integrations(host, &cfg.active_host_id).await;
    let version_statuses = updates::load_version_statuses(host, &cfg.active_host_id).await;
    Ok(ListAcpRemoteRes {
        active_host_id: cfg.active_host_id,
        idle_timeout_secs: cfg.idle_timeout_secs,
        mcp_public_base_url: cfg.mcp_public_base_url,
        hosts,
        harnesses,
        auth_statuses,
        harness_integrations,
        version_statuses,
    })
}

fn static_http_descriptor(cfg: &AcpRemoteConfig) -> AcpHostDescriptor {
    let has_url = !cfg.static_http.endpoint_url.trim().is_empty();
    AcpHostDescriptor {
        id: STATIC_HOST_ID.to_owned(),
        plugin_id: ID.to_owned(),
        service: UI_SERVICE.to_owned(),
        label: "Custom host".to_owned(),
        icon: "globe".to_owned(),
        description: "Your ACP proxy · runs agents".to_owned(),
        connection_id: None,
        kind: AcpHostKind::StaticHttp,
        priority: 50,
        enabled: !cfg.disabled_hosts.iter().any(|id| id == STATIC_HOST_ID),
        readiness: if has_url {
            AcpHostReadiness::Ready
        } else {
            AcpHostReadiness::NeedsSetup
        },
        status_detail: Some(if has_url {
            format!("Endpoint: {}", cfg.static_http.endpoint_url)
        } else {
            "Enter your proxy endpoint URL and Bearer token".to_owned()
        }),
        config_fields: static_http_fields(cfg),
        actions: Vec::new(),
    }
}

fn static_http_fields(cfg: &AcpRemoteConfig) -> Vec<AcpConfigField> {
    let has_token = !cfg.static_http.bearer_token.trim().is_empty();
    let has_access_id = cfg.static_http.extra_headers.contains_key(ACCESS_ID_HEADER);
    let has_access_secret = cfg
        .static_http
        .extra_headers
        .contains_key(ACCESS_SECRET_HEADER);
    vec![
        AcpConfigField {
            key: "endpoint_url".to_owned(),
            label: "Proxy URL".to_owned(),
            placeholder: "acp.example.com (with scheme)".to_owned(),
            action: "set_static_field".to_owned(),
            secret: false,
            current_value: Some(cfg.static_http.endpoint_url.clone()),
        },
        AcpConfigField {
            key: "bearer_token".to_owned(),
            label: "Bearer Token".to_owned(),
            placeholder: if has_token {
                "•••••••• (configured)".to_owned()
            } else {
                "NACHO_ACP_TOKEN".to_owned()
            },
            action: "set_static_field".to_owned(),
            secret: true,
            current_value: None,
        },
        AcpConfigField {
            key: "access_client_id".to_owned(),
            label: "Access Client ID".to_owned(),
            placeholder: if has_access_id {
                "configured (optional tunnel header)".to_owned()
            } else {
                "Optional tunnel service token ID".to_owned()
            },
            action: "set_static_field".to_owned(),
            secret: false,
            current_value: cfg.static_http.extra_headers.get(ACCESS_ID_HEADER).cloned(),
        },
        AcpConfigField {
            key: "access_client_secret".to_owned(),
            label: "Access Secret".to_owned(),
            placeholder: if has_access_secret {
                "•••••••• (configured)".to_owned()
            } else {
                "Optional tunnel service token secret".to_owned()
            },
            action: "set_static_field".to_owned(),
            secret: true,
            current_value: None,
        },
    ]
}

pub(crate) fn harness_provider_id(harness_id: &str) -> String {
    format!("acp_{harness_id}")
}

pub(crate) async fn sync_provider_preset<H: Host>(host: &H, cfg: &AcpRemoteConfig) {
    let _ = call_void(
        host,
        services::PROVIDERS,
        "unregister_provider",
        &json!({ "id": PROVIDER_ID }),
    )
    .await;
    if let Some(runtime) = cloud::runtime(host).await.ok().flatten() {
        let _ = cloud::sync_cached_providers(host, &runtime).await;
        return;
    }
    let harnesses = effective_harnesses(host, cfg).await.unwrap_or_default();
    let host_ready = is_host_configured(host, cfg).await;
    let auth_by_harness: BTreeMap<String, AcpAuthState> =
        auth::load_cached_statuses(host, &cfg.active_host_id)
            .await
            .into_iter()
            .map(|s| (s.harness_id, s.state))
            .collect();
    let ready = |harness: &AcpHarnessProfile| {
        host_ready && harness.enabled && (harness.auth.is_none()
            || auth_by_harness.get(&harness.id) == Some(&AcpAuthState::SignedIn))
    };
    let warm = harnesses.iter().any(ready)
        && updates::resolve_warm_endpoint_no_wake(host, cfg).await.is_some();
    let catalogs = models::load_cached_for_host(host, &cfg.active_host_id).await;
    for harness in &harnesses {
        let preset = preset_for_harness(harness, catalogs.get(&harness.id), ready(harness), warm);
        let req = RegisterProviderReq { preset };
        let _ = call_void(host, services::PROVIDERS, "register_provider", &req).await;
    }
}

pub(crate) fn preset_for_harness(
    harness: &AcpHarnessProfile,
    catalog: Option<&AcpDiscoveredCatalog>,
    ready: bool,
    warm: bool,
) -> ProviderPreset {
    let (models, model_labels, model_reasoning_levels, model_reasoning_options) =
        resolve_harness_models(harness, catalog);
    let model_audio = models.iter().map(|id| {
        let supported = catalog.and_then(|c| c.models.iter().find(|m| &m.id == id))
            .is_some_and(|m| m.supports_audio);
        (id.clone(), supported)
    }).collect();
    let model_vision = models.iter().map(|m| (m.clone(), true)).collect();
    ProviderPreset {
        id: harness_provider_id(&harness.id),
        plugin_id: ID.to_owned(),
        service: services::ACP_REMOTE.to_owned(),
        label: harness.label.clone(),
        icon: harness.icon.clone().or_else(|| Some("terminal".to_owned())),
        protocol: format!("acp:{}", harness.id),
        default_base_url: String::new(),
        requires_key: false,
        env_var: None,
        models,
        fast_models: if harness.launch.agent_only.is_none() {
            harness.fast_models.clone()
        } else {
            Vec::new()
        },
        fast_text_ready: ready && warm && harness.launch.agent_only.is_none(),
        model_labels,
        key_source: if ready {
            KeySource::NotRequired
        } else {
            KeySource::Missing
        },
        base_url_override: None,
        masked_key: None,
        model_reasoning_levels,
        model_reasoning_options,
        model_audio,
        model_service_tiers: catalog.map(models::service_tiers).unwrap_or_default(),
        model_vision,
        supported_permission_modes: resolve_harness_permission_modes(harness, catalog),
    }
}

fn resolve_harness_permission_modes(
    harness: &AcpHarnessProfile,
    catalog: Option<&AcpDiscoveredCatalog>,
) -> Vec<nacho_contracts::llm::PermissionMode> {
    use nacho_contracts::llm::PermissionMode;

    if !harness.launch.permission_modes.is_empty() {
        return PermissionMode::ALL
            .into_iter()
            .filter(|m| harness.launch.permission_modes.contains_key(m))
            .collect();
    }
    if let Some(cat) = catalog
        && !cat.available_modes.is_empty()
    {
        let inferred: Vec<PermissionMode> = PermissionMode::ALL
            .into_iter()
            .filter(|mode| {
                cat.available_modes
                    .iter()
                    .any(|raw| PermissionMode::parse(raw) == Some(*mode))
            })
            .collect();
        if !inferred.is_empty() {
            return inferred;
        }
    }
    PermissionMode::ALL.to_vec()
}

type ResolvedModels = (
    Vec<String>,
    BTreeMap<String, String>,
    BTreeMap<String, Vec<nacho_contracts::llm::ReasoningEffort>>,
    BTreeMap<String, Vec<nacho_contracts::llm::ReasoningOption>>,
);

fn resolve_harness_models(
    harness: &AcpHarnessProfile,
    catalog: Option<&AcpDiscoveredCatalog>,
) -> ResolvedModels {
    if let Some(cat) = catalog
        && !cat.models.is_empty()
    {
        let mut ids = Vec::with_capacity(cat.models.len());
        let mut labels = BTreeMap::new();
        let mut levels = BTreeMap::new();
        let mut options = BTreeMap::new();
        for m in &cat.models {
            ids.push(m.id.clone());
            labels.insert(m.id.clone(), m.label.clone());
            levels.insert(m.id.clone(), m.reasoning_levels.clone());
            options.insert(m.id.clone(), m.reasoning_options.clone());
        }
        return (ids, labels, levels, options);
    }
    if !harness.models.is_empty() {
        return (
            harness.models.clone(),
            harness.model_labels.clone(),
            harness.model_reasoning_levels.clone(),
            BTreeMap::new(),
        );
    }
    (
        vec![harness.id.clone()],
        BTreeMap::from([(harness.id.clone(), harness.label.clone())]),
        BTreeMap::new(),
        BTreeMap::new(),
    )
}

pub(crate) async fn is_host_configured<H: Host>(host: &H, cfg: &AcpRemoteConfig) -> bool {
    if cfg.disabled_hosts.contains(&cfg.active_host_id) {
        return false;
    }
    if cfg.active_host_id == STATIC_HOST_ID {
        return !cfg.static_http.endpoint_url.trim().is_empty();
    }
    filtered_hosts(host)
        .await
        .ok()
        .and_then(|map| map.get(&cfg.active_host_id).cloned())
        .is_some_and(|desc| desc.enabled && desc.readiness == AcpHostReadiness::Ready)
}

pub(crate) async fn find_harness<H: Host>(
    host: &H,
    cfg: &AcpRemoteConfig,
    model_id: &str,
) -> Result<AcpHarnessProfile, HostError> {
    let harnesses = effective_harnesses(host, cfg).await?;
    harnesses
        .into_iter()
        .find(|h| h.id == model_id)
        .ok_or_else(|| {
            HostError::new(
                "acp_harness_not_found",
                format!("Unknown ACP harness `{model_id}`"),
            )
        })
}

pub(crate) async fn load_config<H: Host>(host: &H) -> Result<AcpRemoteConfig, HostError> {
    Ok(store::get(host, NAMESPACE, CONFIG_KEY)
        .await?
        .unwrap_or_default())
}

async fn load_harnesses<H: Host>(
    host: &H,
) -> Result<BTreeMap<String, AcpHarnessProfile>, HostError> {
    Ok(store::get(host, NAMESPACE, HARNESSES_KEY)
        .await?
        .unwrap_or_default())
}

pub(crate) async fn effective_harnesses<H: Host>(
    host: &H,
    cfg: &AcpRemoteConfig,
) -> Result<Vec<AcpHarnessProfile>, HostError> {
    let active = active_plugins(host).await;
    let mut merged: BTreeMap<String, AcpHarnessProfile> = load_harnesses(host)
        .await?
        .into_iter()
        .filter(|(_, h)| match (&active, &h.plugin_id) {
            (Some(set), Some(pid)) => set.contains(pid),
            _ => true,
        })
        .collect();
    for custom in &cfg.custom_harnesses {
        merged.insert(custom.id.clone(), custom.clone());
    }
    let disabled: BTreeSet<&str> = cfg.disabled_harnesses.iter().map(String::as_str).collect();
    let mut list: Vec<AcpHarnessProfile> = merged
        .into_values()
        .map(|mut h| {
            if h.launch.agent_only.is_some() {
                h.disable_default_tools = false;
            }
            if disabled.contains(h.id.as_str()) {
                h.enabled = false;
            }
            h
        })
        .collect();
    list.sort_by(|a, b| b.priority.cmp(&a.priority).then_with(|| a.id.cmp(&b.id)));
    Ok(list)
}

async fn load_hosts<H: Host>(
    host: &H,
) -> Result<BTreeMap<String, AcpHostDescriptor>, HostError> {
    Ok(store::get(host, NAMESPACE, HOSTS_KEY)
        .await?
        .unwrap_or_default())
}

pub(crate) async fn filtered_hosts<H: Host>(
    host: &H,
) -> Result<BTreeMap<String, AcpHostDescriptor>, HostError> {
    let hosts = load_hosts(host).await?;
    let Some(active) = active_plugins(host).await else {
        return Ok(hosts);
    };
    Ok(hosts
        .into_iter()
        .filter(|(_, desc)| active.contains(&desc.plugin_id))
        .collect())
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

fn order_host(left: &AcpHostDescriptor, right: &AcpHostDescriptor) -> Ordering {
    right
        .priority
        .cmp(&left.priority)
        .then_with(|| left.id.cmp(&right.id))
}

fn update_header(headers: &mut BTreeMap<String, String>, key: &str, value: String) {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        headers.remove(key);
    } else {
        headers.insert(key.to_owned(), trimmed.to_owned());
    }
}

fn extract_field(payload: &Value, field_id: &str, key: &str) -> Option<String> {
    if let Some(val) = payload.get(key).and_then(Value::as_str) {
        let t = val.trim();
        if !t.is_empty() {
            return Some(t.to_owned());
        }
    }
    if let Some(val) = payload.get("value").and_then(Value::as_str) {
        let t = val.trim();
        if !t.is_empty() {
            return Some(t.to_owned());
        }
    }
    payload
        .get("fields")
        .and_then(|f| {
            f.get(field_id)
                .or_else(|| f.get(key))
                .or_else(|| f.as_object().and_then(|obj| obj.values().next()))
        })
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

pub(crate) async fn emit_updated<H: Host>(host: &H) -> Result<(), HostError> {
    let _ = host.emit(topics::UPDATES_CHANGED, Value::Null).await;
    host.emit(
        topics::UI_UPDATED,
        json!({ "kind": "acp_remote", "plugin_id": ID }),
    )
    .await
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

pub(crate) fn append_url_path(base: &str, suffix: &str) -> String {
    let trimmed = base.trim();
    if let Some((before, query)) = trimmed.split_once('?') {
        if let Some((s_path, s_query)) = suffix.split_once('?') {
            return format!(
                "{}{s_path}?{query}&{s_query}",
                before.trim_end_matches('/')
            );
        }
        format!("{}{suffix}?{query}", before.trim_end_matches('/'))
    } else {
        format!("{}{suffix}", trimmed.trim_end_matches('/'))
    }
}

fn unknown(service: &str, method: &str) -> HostError {
    HostError::new(
        "unknown_method",
        format!("unsupported call {service}.{method}"),
    )
}
