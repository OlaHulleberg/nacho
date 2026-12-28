use std::collections::BTreeMap;

use nacho_contracts::accounts::{
    AccountProvider, AccountScope, AccountStatus, RegisterAccountReq, UnregisterAccountReq,
};
use nacho_contracts::agent::{
    FollowUpApplyRes, LoopPhase, ResumeReq, RunTurnReq, SteerReq, TurnRes,
};
use nacho_contracts::http::{HttpRequest, HttpResponse, HttpStreamReq};
use nacho_contracts::runtime::{
    CAPABILITY_REMOTE_WORKSPACE, ComputeSessionReq, IntegrationSettingsReq, IntegrationSettingsRes,
    RegisterRuntimeReq, RemoteGitDiffReq, RuntimeDeployPlan, RuntimeDeploymentInventory,
    RuntimeReadiness, RuntimeTarget, SetDefaultRuntimeReq, UnregisterRuntimeReq,
};
use nacho_contracts::services;
use nacho_contracts::session::AppendEventReq;
use nacho_contracts::topics;
use nacho_contracts::ui::{UiActionReq, UiActionRes};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::cancel;
use crate::host::{Host, HostError, call_json, call_void, decode, encode};
use crate::inventory;
use crate::manifest::{
    CLEAR_UPDATE_NOTICE_TOPIC, CONFIG_KEY, ID, INVENTORY_KEY, LOCAL, NAMESPACE, PENDING_CONFIG_KEY,
    RUNTIME_ID, SERVICE, UI_COMPUTE_SERVICE, UI_SHELL_SERVICE, UPDATE_UI_KEY,
};
use crate::profile_sync;
use crate::provision;
use crate::store;
use crate::sync;
use crate::update;

#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub(crate) struct CloudflareConfig {
    pub account: String,
    #[serde(default)]
    pub account_id: Option<String>,
    #[serde(default)]
    pub r2: Option<bool>,
    pub worker_url: String,
    #[serde(default)]
    pub device_id: Option<String>,
    #[serde(default)]
    pub deployment_id: Option<String>,
    #[serde(default)]
    pub api_token: Option<String>,
    #[serde(default)]
    pub worker_api: u32,
    #[serde(default)]
    pub observed: Option<crate::release::Observation>,
    #[serde(default)]
    pub available: Option<crate::release::Release>,
    #[serde(default = "crate::release::default_channel")]
    pub channel: String,
}

pub(crate) const ENROLLMENT_REQUIRED: &str =
    "Device enrollment required. Reconnect to enroll this device.";

impl CloudflareConfig {
    pub(crate) fn enrolled(&self) -> bool {
        self.device_id.is_some()
            && self
                .api_token
                .as_deref()
                .is_some_and(|token| token.starts_with("ndev_"))
    }
}

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    let entry = json!({
        "id": "nacho.runtime.cloudflare.entry", "slot": "onboarding:entry",
        "plugin_id": ID, "service": SERVICE, "priority": 10, "scoped_invalidation": true,
        "metadata": {
            "label": "Cloudflare", "icon": include_str!("../../sandbox-cloudflare/icon.svg"),
            "runtime_id": RUNTIME_ID, "capabilities": ["account_sync", "worker_secret", "device_pairing"]
        }
    });
    let _ = call_void(host, UI_SHELL_SERVICE, "register_slot_provider", &entry).await;
    let _ = sync::migrate_initialized_markers(host).await;
    match stored_config(host).await? {
        Some(config) if config.enrolled() => mount_connected(host, config).await,
        Some(config) => {
            register_account(
                host,
                AccountStatus::SignedOut,
                display_account_identity(&config.account),
                Some(ENROLLMENT_REQUIRED.to_owned()),
                "enroll_existing_account",
            )
            .await;
            let mut target = target(
                TargetState {
                    readiness: RuntimeReadiness::NeedsAuth,
                    status_detail: Some(ENROLLMENT_REQUIRED.to_owned()),
                    deploy_plan: None,
                    inventory: None,
                },
                Vec::new(),
            );
            target.connect_action = Some("enroll_existing_account".into());
            target.connect_label = Some("Reconnect & enroll".into());
            call_void(
                host,
                services::RUNTIMES,
                "register",
                &RegisterRuntimeReq { target },
            )
            .await
        }
        None => {
            register_account(host, AccountStatus::SignedOut, None, None, "sign_in").await;
            register_target(host, RuntimeReadiness::NeedsAuth, None).await
        }
    }
}

pub(crate) async fn unmount<H: Host>(host: &H) -> Result<(), HostError> {
    crate::decisions::clear_all(host).await;
    profile_sync::cancel(host).await;
    let _ = call_void(
        host,
        UI_SHELL_SERVICE,
        "unregister_plugin",
        &json!({ "plugin_id": ID }),
    )
    .await;
    unregister_account(host).await;
    let request = UnregisterRuntimeReq {
        id: RUNTIME_ID.to_owned(),
    };
    let _ = call_void(host, services::RUNTIMES, "unregister", &request).await;
    Ok(())
}

pub(crate) async fn handle_event<H: Host>(
    host: &H,
    topic: &str,
    data: Value,
) -> Result<(), HostError> {
    if topic == topics::FOLLOWUPS_UPDATED {
        crate::followups_cache::push(host, data).await;
        return Ok(());
    }
    profile_sync::event(host, topic, &data).await;
    if topic == CLEAR_UPDATE_NOTICE_TOPIC {
        update::handle_clear_notice(host).await?;
    }
    if topic == topics::UI_UPDATED && data["kind"] == "runtimes" {
        crate::decisions::reconcile_assignments(host).await;
    }
    Ok(())
}

async fn mount_connected<H: Host>(host: &H, config: CloudflareConfig) -> Result<(), HostError> {
    profile_sync::connect(host, &config).await;
    let cached = cached_inventory(host, &config).await;
    register_ready_inventory(host, &config, cached).await
}

pub(crate) async fn cached_inventory<H: Host>(
    host: &H,
    config: &CloudflareConfig,
) -> RuntimeDeploymentInventory {
    let mut cached = store::get::<RuntimeDeploymentInventory, _>(host, NAMESPACE, INVENTORY_KEY)
        .await
        .ok()
        .flatten()
        .filter(|inv| {
            inv.endpoint.as_ref() == Some(&config.worker_url)
                && inv.account.as_ref() == Some(&config.account)
        })
        .unwrap_or_else(|| inventory::baseline_inventory(config));
    let update_state = crate::update::load_update_state(host).await;
    inventory::sync_update_state(&mut cached, config, &update_state);
    cached
}

pub(crate) async fn register_ready_inventory<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    inv: RuntimeDeploymentInventory,
) -> Result<(), HostError> {
    register_account(
        host,
        AccountStatus::SignedIn,
        display_account_identity(&config.account),
        None,
        "sign_in",
    )
    .await;
    let detail = if inv.update_available {
        format!("Connected ({}) · Update available", config.account)
    } else {
        format!("Connected ({})", config.account)
    };
    register_target_full(host, RuntimeReadiness::Ready, Some(detail), None, Some(inv)).await
}

pub(crate) struct Caller {
    is_host: bool,
    local_ui: bool,
}

pub(crate) fn caller(is_host: bool, content_type: &str) -> Caller {
    Caller {
        is_host,
        local_ui: is_host && content_type == "application/vnd.nacho.local-ui+json",
    }
}

pub(crate) async fn dispatch<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
    caller: Caller,
) -> Result<Value, HostError> {
    if service == crate::manifest::UPDATE_SERVICE {
        return crate::managed::dispatch(host, method, input).await;
    }
    if service != SERVICE {
        return Err(unknown(service, method));
    }
    if method == "device_identity" {
        return device_identity(host, caller, input).await;
    }
    if method == "adopt_device" {
        if !caller.is_host {
            return Err(HostError::new("forbidden_caller", "Only the host can adopt a device."));
        }
        return crate::account::adopt_device(host, input).await;
    }
    if method == "render_ui" {
        return render_ui(host, &input).await;
    }
    if method == "ui_action" {
        if input["action_id"] == "show_pairing_qr" {
            let desktop = caller.local_ui && input["client_context"]["form_factor"] == "desktop";
            return pairing_action(host, decode(input)?, desktop).await;
        }
        return ui_action(host, decode(input)?).await;
    }
    if method == "hydrate_before" {
        return profile_sync::window::hydrate(host, decode(input)?).await;
    }
    if method == "read_attachment" {
        return read_attachment(host, decode(input)?).await;
    }
    if method == "integration_settings" {
        return integration_settings(host, decode(input)?).await;
    }
    if let Some(res) = dispatch_lifecycle(host, method).await? {
        return encode(&res);
    }
    if let Some(result) = crate::account::dispatch(host, method, &input).await? {
        return Ok(result);
    }
    dispatch_runtime(host, method, input).await
}

async fn dispatch_lifecycle<H: Host>(
    host: &H,
    method: &str,
) -> Result<Option<UiActionRes>, HostError> {
    let res = match method {
        "sign_in" => sign_in(host).await?,
        "preview_deploy" => preview_deploy(host).await?,
        "confirm_deploy" => confirm_deploy(host).await?,
        "reconnect_existing" => reconnect_existing(host).await?,
        "cancel_deploy" => cancel_deploy(host).await?,
        "refresh_deployments" => refresh_deployments(host).await?,
        "check_worker" => update::check_worker(host).await?,
        "update_worker" => update::run_update_worker(host, true).await?,
        "dismiss_worker_update" => update::dismiss_worker_update(host).await?,
        "sleep_all" => sleep_all(host).await?,
        "sign_out" => sign_out(host).await?,
        _ => return Ok(None),
    };
    Ok(Some(res))
}

async fn dispatch_runtime<H: Host>(
    host: &H,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    match method {
        "pool_operation" => crate::pool::operation(host, input).await,
        "run_turn" => run_turn(host, decode(input)?).await,
        "steer" => steer(host, decode(input)?).await,
        "followups_read" | "followups_apply" => followups_call(host, method, input).await,
        "resume" => resume(host, decode(input)?).await,
        "cancel_turn" => cancel::cancel_turn(host, decode(input)?).await,
        "turn_status" => cancel::turn_status(host, decode(input)?).await,
        "compute_status" => compute_status(host, decode(input)?).await,
        "sleep_compute" => sleep_compute(host, decode(input)?).await,
        "pull_changes" => pull_changes(host, decode(input)?).await,
        "remote_git_status" => remote_git_status(host, decode(input)?).await,
        "remote_git_diff" => remote_git_diff(host, decode(input)?).await,
        "decision_action" => encode(&crate::decisions::decision_action(host, decode(input)?).await?),
        _ => Err(unknown(SERVICE, method)),
    }
}

async fn pairing_action(
    host: &impl Host,
    request: UiActionReq,
    desktop: bool,
) -> Result<Value, HostError> {
    if !desktop || request.service != SERVICE {
        return encode(&failed(
            "Open Devices on this desktop to show a pairing code.".into(),
        ));
    }
    let response = match crate::account::show_pairing_qr(host, &request.payload).await {
        Ok(data) => done(data),
        Err(error) => failed(error.message),
    };
    encode(&response)
}

async fn ui_action<H: Host>(host: &H, request: UiActionReq) -> Result<Value, HostError> {
    let response = match dispatch_lifecycle(host, &request.action_id).await? {
        Some(res) => res,
        None => match crate::account::dispatch(host, &request.action_id, &request.payload).await {
            Ok(Some(data)) => done(data),
            Ok(None) => failed(format!("unsupported action {}", request.action_id)),
            Err(error) => failed(error.message),
        },
    };
    encode(&response)
}

async fn render_ui<H: Host>(_host: &H, _input: &Value) -> Result<Value, HostError> {
    Ok(Value::Null)
}

async fn sign_in<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let res = preview_deploy(host).await?;
    let open_sheet = UiActionReq {
        surface_id: ID.to_owned(),
        plugin_id: ID.to_owned(),
        service: UI_COMPUTE_SERVICE.to_owned(),
        action_id: "open_provider".to_owned(),
        payload: json!({ "key": RUNTIME_ID }),
    };
    let opened =
        call_json::<_, _, UiActionRes>(host, UI_COMPUTE_SERVICE, "ui_action", &open_sheet)
            .await
            .is_ok_and(|action| action.ok);
    if !opened {
        let open_settings = UiActionReq {
            surface_id: ID.to_owned(),
            plugin_id: ID.to_owned(),
            service: UI_SHELL_SERVICE.to_owned(),
            action_id: "set_view".to_owned(),
            payload: json!({ "view": "settings", "tab": "runtimes" }),
        };
        let _ = call_void(host, UI_SHELL_SERVICE, "ui_action", &open_settings).await;
    }
    Ok(res)
}

async fn preview_deploy<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let (detail, plan) = match crate::account::probe_existing(host).await {
        Some(existing) => (
            "Existing Nacho deployment found — ready to reconnect".to_owned(),
            inventory::reconnect_plan(&existing),
        ),
        None => (
            "Review resources and estimated costs before deploying".to_owned(),
            inventory::deploy_plan(),
        ),
    };
    register_target_full(
        host,
        RuntimeReadiness::NeedsAuth,
        Some(detail),
        Some(plan),
        None,
    )
    .await?;
    emit_updated(host).await?;
    Ok(done(json!({ "reviewing_deploy": true })))
}

async fn cancel_deploy<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    register_target(host, RuntimeReadiness::NeedsAuth, None).await?;
    emit_updated(host).await?;
    Ok(done(json!({ "cancelled": true })))
}

async fn refresh_deployments<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let Ok(mut config) = load_config(host).await else {
        return Ok(failed(
            "Connect Cloudflare first to inspect deployments.".to_owned(),
        ));
    };
    let verified = crate::rollout::Record::observe(host, &mut config)
        .await
        .is_ok();
    if verified {
        let _ = store::put(host, NAMESPACE, CONFIG_KEY, &config).await;
        emit_sidebar_slots_updated(host).await;
    }
    let mut inv = inventory::fetch_inventory(host, &config).await;
    let update_state = crate::update::load_update_state(host).await;
    inventory::sync_update_state(&mut inv, &config, &update_state);
    if verified {
        inventory::append_boat(host, &config, &mut inv).await;
    }
    let _ = store::put(host, NAMESPACE, INVENTORY_KEY, &inv).await;
    register_ready_inventory(host, &config, inv.clone()).await?;
    emit_updated(host).await?;
    Ok(UiActionRes {
        ok: true,
        message: Some(format!(
            "Refreshed Nacho deployments ({} active, {} standby)",
            inv.active_instances, inv.standby_instances
        )),
        data: json!({ "inventory": inv }),
    })
}

async fn sleep_all<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let Ok(config) = load_config(host).await else {
        return Ok(failed("Connect Cloudflare first.".to_owned()));
    };
    let current = inventory::fetch_inventory(host, &config).await;
    let active_names = inventory::active_sandbox_names(&current);
    let mut slept = 0_usize;
    for name in &active_names {
        if sync::sleep_compute(host, &config, name).await.is_ok() {
            slept += 1;
        }
    }
    let updated = inventory::fetch_inventory(host, &config).await;
    let _ = store::put(host, NAMESPACE, INVENTORY_KEY, &updated).await;
    register_target_full(
        host,
        RuntimeReadiness::Ready,
        Some(format!("Connected ({})", config.account)),
        None,
        Some(updated.clone()),
    )
    .await?;
    emit_updated(host).await?;
    Ok(UiActionRes {
        ok: true,
        message: Some(format!("Put {slept} active sandbox(es) to sleep")),
        data: json!({ "slept": slept, "inventory": updated }),
    })
}

pub(crate) async fn set_setup_phase<H: Host>(host: &H, detail: &str) -> Result<(), HostError> {
    register_account(
        host,
        AccountStatus::SigningIn,
        None,
        Some(detail.to_owned()),
        "sign_in",
    )
    .await;
    register_target(host, RuntimeReadiness::SettingUp, Some(detail.to_owned())).await?;
    emit_updated(host).await
}

async fn confirm_deploy<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    set_setup_phase(host, "Checking Cloudflare sign-in...").await?;
    let saved = stored_config(host).await?;
    if let Some(config) = saved.as_ref().filter(|c| c.enrolled()) {
        return match provision::update_existing(host, config.clone(), true).await {
            Ok(deployment) => finish_sign_in(host, deployment.config).await,
            Err(error) => fail(host, error.message).await,
        };
    }
    match crate::account::connect_auto(host, &Value::Null).await {
        Ok(value) => Ok(done(value)),
        Err(error) => fail(host, error.message).await,
    }
}

async fn reconnect_existing<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    set_setup_phase(host, "Reconnecting to Cloudflare...").await?;
    match crate::account::connect(host, &Value::Null, false).await {
        Ok(value) => Ok(done(value)),
        Err(error) => fail(host, error.message).await,
    }
}

pub(crate) async fn finish_sign_in<H: Host>(
    host: &H,
    config: CloudflareConfig,
) -> Result<UiActionRes, HostError> {
    store::put(host, NAMESPACE, CONFIG_KEY, &config).await?;
    profile_sync::connect(host, &config).await;
    store::delete(host, NAMESPACE, PENDING_CONFIG_KEY).await;
    update::clear_update_state(host).await;
    let inv = inventory::baseline_inventory(&config);
    let _ = store::put(host, NAMESPACE, INVENTORY_KEY, &inv).await;
    register_ready_inventory(host, &config, inv).await?;
    emit_sidebar_slots_updated(host).await;
    emit_updated(host).await?;
    Ok(UiActionRes {
        ok: true,
        message: Some("Connected to Cloudflare".to_owned()),
        data: json!({ "account": config.account, "worker_url": config.worker_url }),
    })
}

async fn session_event(host: &impl Host, topic: &str, config: &CloudflareConfig) {
    let data = json!({"worker_url":config.worker_url,"device_id":config.device_id});
    let _ = host.emit(topic, data).await;
}

pub(crate) async fn report_http_status(host: &impl Host, config: &CloudflareConfig, status: u16) {
    if status == 401 && config.enrolled()
        && let Ok(Some(saved)) = stored_config(host).await
        && saved.device_id == config.device_id && saved.worker_url == config.worker_url
    {
        session_event(host, crate::manifest::DEVICE_UNAUTHORIZED_TOPIC, config).await;
    }
}

async fn restore_local_default(host: &impl Host) -> Result<(), HostError> {
    if let Ok(list) = host.call(services::RUNTIMES, "list", json!({})).await
        && list["runtimes"].as_array().is_some_and(|rows| rows.iter().any(|r| r["id"] == LOCAL)) {
        set_default(host, LOCAL).await?;
    }
    Ok(())
}

pub(crate) async fn sign_out<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let previous = stored_config(host).await.ok().flatten();
    crate::decisions::clear_all(host).await;
    for key in [
        CONFIG_KEY,
        PENDING_CONFIG_KEY,
        INVENTORY_KEY,
        UPDATE_UI_KEY,
        crate::rollout::DEPLOY_LEASE_KEY,
    ] {
        store::delete(host, NAMESPACE, key).await;
    }
    profile_sync::cancel(host).await;
    crate::pool::clear_cached_revision(host).await;
    register_account(host, AccountStatus::SignedOut, None, None, "sign_in").await;
    register_target(host, RuntimeReadiness::NeedsAuth, None).await?;
    if let Some(c) = previous {
        session_event(host, crate::manifest::SIGNED_OUT_TOPIC, &c).await;
    }
    restore_local_default(host).await?;
    emit_sidebar_slots_updated(host).await;
    emit_updated(host).await?;
    Ok(done(json!({ "signed_out": true })))
}

fn display_account_identity(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_suffix("'s Account")
        .or_else(|| trimmed.strip_suffix("'s account"))
        .unwrap_or(trimmed)
        .trim();
    (!stripped.is_empty()).then(|| stripped.to_owned())
}

async fn register_account<H: Host>(
    host: &H,
    status: AccountStatus,
    identity: Option<String>,
    detail: Option<String>,
    sign_in_action: &str,
) {
    let req = RegisterAccountReq {
        provider: AccountProvider {
            id: RUNTIME_ID.to_owned(),
            plugin_id: ID.to_owned(),
            service: SERVICE.to_owned(),
            label: "Cloudflare".to_owned(),
            icon: "cloud".to_owned(),
            scope: AccountScope::Workspace,
            priority: 100,
            status,
            identity,
            detail,
            sign_in_action: Some(sign_in_action.to_owned()),
            sign_out_action: Some("sign_out".to_owned()),
        },
    };
    let _ = call_void(host, services::ACCOUNTS, "register", &req).await;
}

async fn unregister_account<H: Host>(host: &H) {
    let req = UnregisterAccountReq {
        id: RUNTIME_ID.to_owned(),
    };
    let _ = call_void(host, services::ACCOUNTS, "unregister", &req).await;
}

pub(crate) async fn fail<H: Host>(host: &H, message: String) -> Result<UiActionRes, HostError> {
    register_account(
        host,
        AccountStatus::Error,
        None,
        Some(message.clone()),
        "sign_in",
    )
    .await;
    register_target(host, RuntimeReadiness::Error, Some(message.clone())).await?;
    emit_updated(host).await?;
    Ok(failed(message))
}

const MAX_DO_RESET_RETRIES: usize = 2;

async fn require_compatible_worker<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session_id: &str,
) -> Result<(), HostError> {
    if config
        .observed
        .as_ref()
        .is_some_and(|obs| !obs.compatible())
    {
        finish_turn_local(host, session_id).await;
        let error = HostError::new(
            "cloudflare_api",
            "Worker API is incompatible with this desktop. Check for updates.",
        );
        record_turn_error(host, session_id, &error).await?;
        return Err(error);
    }
    Ok(())
}

async fn sync_events_if_needed<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session_id: &str,
    result: &Result<(TurnRes, bool), HostError>,
) -> Result<(), HostError> {
    if matches!(result, Ok((_, true)))
        || matches!(result, Err(error) if error.code == "attachment_upload")
    {
        return Ok(());
    }
    sync_remote_events(host, config, session_id).await
}

async fn handoff_external_recovery<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session_id: &str,
    turn: &TurnRes,
    caught_up: bool,
) -> Result<Value, HostError> {
    let replay = if caught_up {
        Ok(())
    } else {
        sync_remote_events(host, config, session_id).await
    };
    profile_sync::busy(host, config, session_id).await;
    replay?;
    emit_updated(host).await?;
    encode(turn)
}

async fn run_turn<H: Host>(host: &H, request: RunTurnReq) -> Result<Value, HostError> {
    let config = load_config(host).await?;
    let turn_guard = cancel::begin_local_turn(&request.session_id);
    begin_turn_local(host, &request).await?;
    require_compatible_worker(host, &config, &request.session_id).await?;
    let result = match run_turn_synced(host, &config, &request).await {
        Ok(None) => {
            drop(turn_guard);
            profile_sync::busy(host, &config, &request.session_id).await;
            return Ok(json!({"session_id":request.session_id,"queued":true}));
        }
        Ok(Some(turn)) => Ok(turn),
        Err(error) => Err(error),
    };
    if let Err(ref error) = result
        && error.code == "turn_busy"
    {
        drop(turn_guard);
        profile_sync::busy(host, &config, &request.session_id).await;
        return Err(error.clone());
    }
    if let Ok((ref turn, caught_up)) = result
        && matches!(turn.phase, LoopPhase::PendingExternal { .. })
    {
        drop(turn_guard);
        return handoff_external_recovery(host, &config, &request.session_id, turn, caught_up)
            .await;
    }
    finish_run_turn(host, &config, request.session_id, result, turn_guard).await
}

async fn finish_run_turn<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session_id: String,
    result: Result<(TurnRes, bool), HostError>,
    turn_guard: cancel::LocalTurnGuard,
) -> Result<Value, HostError> {
    let was_cancelled = cancel::is_locally_cancelled(host, &session_id).await;
    finish_local_writer(host, config, &session_id, turn_guard).await;
    let replay = sync_events_if_needed(host, config, &session_id, &result).await;
    match result {
        Ok((turn, _)) => {
            replay?;
            emit_updated(host).await?;
            encode(&turn)
        }
        Err(_) if was_cancelled => {
            emit_updated(host).await?;
            encode(&TurnRes {
                stop: Some(nacho_contracts::agent::TurnStop {
                    reason: "cancelled".into(),
                    message: "Stopped.".into(),
                    retryable: false,
                }),
                session_id,
                turn_id: 0,
                step: 0,
                phase: LoopPhase::Completed {
                    answer: "Stopped.".to_owned(),
                },
                steps_executed: 0,
            })
        }
        Err(error) => {
            record_turn_error(host, &session_id, &error).await?;
            Err(error)
        }
    }
}

async fn run_turn_synced<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    request: &RunTurnReq,
) -> Result<Option<(TurnRes, bool)>, HostError> {
    crate::input_files::stage(host, config, &request.session_id, &request.attachments).await?;
    sync::sync_project_workspace(host, config, &request.session_id).await?;
    if cancel::is_locally_cancelled(host, &request.session_id).await {
        return Err(HostError::new("cancelled", "Stopped before cloud dispatch"));
    }
    execute_turn_with_recovery(host, config, request).await
}

async fn begin_turn_local<H: Host>(host: &H, request: &RunTurnReq) -> Result<(), HostError> {
    cancel::clear_local_cancel(host, &request.session_id).await;
    set_loop_status(
        host,
        &request.session_id,
        true,
        Some("Starting in Cloud..."),
    )
    .await;
    emit_updated(host).await
}

pub(crate) async fn finish_local_writer(
    host: &impl Host,
    config: &CloudflareConfig,
    id: &str,
    guard: cancel::LocalTurnGuard,
) {
    finish_turn_local(host, id).await;
    drop(guard);
    let key = format!("remote_pending:{id}");
    if store::get::<bool, _>(host, NAMESPACE, &key)
        .await
        .ok()
        .flatten()
        == Some(true)
    {
        store::delete(host, NAMESPACE, &key).await;
        profile_sync::adopt_orphaned(host, config, id).await;
    }
    crate::followups_cache::refresh_if_nonempty(host, id).await;
}

pub(crate) async fn finish_turn_local<H: Host>(host: &H, session_id: &str) {
    cancel::clear_local_cancel(host, session_id).await;

    store::delete(host, "loop_pending_user", session_id).await;
    store::delete(host, "loop_stream", session_id).await;
    store::delete(host, "exec_stream", session_id).await;
    set_loop_status(host, session_id, false, None).await;
}

async fn record_turn_error<H: Host>(
    host: &H,
    session_id: &str,
    error: &HostError,
) -> Result<(), HostError> {
    let err_event = AppendEventReq {
        session_id: session_id.to_owned(),
        kind: "error".to_owned(),
        payload: json!({ "role": "system", "content": error.message }),
    };
    let _ = call_void(host, services::SESSION, "append_event", &err_event).await;
    emit_updated(host).await
}

async fn execute_turn_with_recovery<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    request: &RunTurnReq,
) -> Result<Option<(TurnRes, bool)>, HostError> {
    let mut result = post_stream(host, config, &request.session_id, "turn", request).await;
    let resume_req = ResumeReq {
        session_id: request.session_id.clone(),
        step_budget: request.step_budget,
    };
    let mut attempt = 0;
    while let Err(ref error) = result {
        if attempt >= MAX_DO_RESET_RETRIES
            || !is_transient_do_reset(error)
            || cancel::is_locally_cancelled(host, &request.session_id).await
        {
            break;
        }
        attempt += 1;
        set_loop_phase(host, &request.session_id, "Reconnecting to Cloud...").await;
        sync_remote_events(host, config, &request.session_id).await?;
        result = post_stream(host, config, &request.session_id, "resume", &resume_req).await;
    }
    result
}

pub(crate) fn is_transient_do_reset(error: &HostError) -> bool {
    let lower = error.message.to_ascii_lowercase();
    error.code == "cloudflare_stream_incomplete"
        || lower.contains("durable object reset")
        || lower.contains("code was updated")
        || lower.contains("durable object is overloaded")
        || lower.contains("unexpected eof")
        || lower.contains("connection reset")
        || lower.contains("stream closed before completion")
}

async fn compute_status<H: Host>(host: &H, request: ComputeSessionReq) -> Result<Value, HostError> {
    let config = load_config(host).await?;
    encode(&sync::compute_status(host, &config, &request.session_id).await)
}

async fn sleep_compute<H: Host>(host: &H, request: ComputeSessionReq) -> Result<Value, HostError> {
    let config = load_config(host).await?;
    let status = sync::sleep_compute(host, &config, &request.session_id).await?;
    emit_updated(host).await?;
    encode(&status)
}

async fn pull_changes<H: Host>(host: &H, request: ComputeSessionReq) -> Result<Value, HostError> {
    let config = load_config(host).await?;
    let res = sync::pull_changes(host, &config, &request.session_id).await?;
    emit_updated(host).await?;
    encode(&res)
}

async fn remote_git_status<H: Host>(
    host: &H,
    request: ComputeSessionReq,
) -> Result<Value, HostError> {
    let config = load_config(host).await?;
    encode(&sync::remote_git_status(host, &config, &request.session_id).await?)
}

async fn remote_git_diff<H: Host>(host: &H, request: RemoteGitDiffReq) -> Result<Value, HostError> {
    let config = load_config(host).await?;
    encode(
        &sync::remote_git_diff(host, &config, &request.session_id, request.path.as_deref()).await?,
    )
}

async fn post_stream<H, Req>(
    host: &H,
    config: &CloudflareConfig,
    session_id: &str,
    action: &str,
    request: &Req,
) -> Result<Option<(TurnRes, bool)>, HostError>
where
    H: Host,
    Req: Serialize,
{
    let root = profile_sync::root_session_id(host, session_id).await?;
    let stream_url = worker_endpoint(config, &root, &format!("{action}/stream"));
    let body = serde_json::to_string(request)
        .map_err(|error| HostError::new("serialize", error.to_string()))?;
    let mut headers = auth_headers(config);
    headers.insert("content-type".to_owned(), "application/json".to_owned());
    let stream_req = HttpStreamReq {
        method: "POST".to_owned(),
        url: stream_url.clone(),
        headers,
        body: Some(body),
        session_id: session_id.to_owned(),
        protocol: "nacho-turn".to_owned(),
        delta_extractor: None,
    };
    let resp: HttpResponse = call_json(host, services::HTTP, "request_stream", &stream_req).await?;
    report_http_status(host, config, resp.status).await;
    if resp.status >= 400 {
        return Err(http_status_error(&stream_url, resp.status, &resp.body));
    }
    let caught_up = resp
        .headers
        .get("x-nacho-replay-caught-up")
        .is_some_and(|v| v == "1");
    if resp.status == 202 && action == "turn" {
        let body: Value = serde_json::from_str(&resp.body)
            .map_err(|e| HostError::new("queued", e.to_string()))?;
        let applied: FollowUpApplyRes = decode(body["followups"].clone())?;
        if body["queued"] != true || applied.session_id != session_id {
            return Err(HostError::new("queued", "Invalid queued response"));
        }
        crate::followups_cache::store_apply(host, &applied).await;
        return Ok(None);
    }
    parse_stream_turn(&resp.body).map(|turn| Some((turn, caught_up)))
}

fn forbidden_reason(body: &str) -> Option<String> {
    let value = serde_json::from_str::<Value>(body).ok()?;
    let error = &value["error"];
    let reason = error["code"]
        .as_str()
        .or_else(|| value["code"].as_str())
        .or_else(|| error.as_str())
        .or_else(|| error["message"].as_str())
        .or_else(|| value["message"].as_str())?
        .trim();
    let auth = reason
        .to_ascii_lowercase()
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .any(|word| {
            matches!(
                word,
                "auth"
                    | "authentication"
                    | "authorization"
                    | "unauthorized"
                    | "unauthenticated"
                    | "forbidden"
                    | "token"
            )
        });
    if reason.is_empty() || auth {
        return None;
    }
    Some(match reason {
        "unsupported_pool_operation" => {
            "Unsupported pool operation (unsupported_pool_operation)".into()
        }
        "use_pool_management" => "Use the pool management endpoint (use_pool_management)".into(),
        other => other.chars().take(240).collect(),
    })
}

fn workspace_conflict_detail(body: &str) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    let raw = value.get("message").or_else(||value.get("error")).and_then(Value::as_str).unwrap_or("Workspace conflict").trim();
    if value["code"] != "workspace_conflict" && !raw.contains("[workspace_conflict]") {
        return None;
    }
    let mut detail = raw;
    loop {
        let trimmed = detail.trim();
        let Some(rest) = trimmed.strip_prefix("plugin error [") else {
            detail = trimmed;
            break;
        };
        let Some((_, after)) = rest.split_once("]: ") else {
            detail = trimmed;
            break;
        };
        detail = after.trim();
    }
    if detail.is_empty() || detail.contains("[workspace_conflict]") {
        return None;
    }
    Some(detail.to_owned())
}

pub(crate) fn http_status_error(url: &str, status: u16, body: &str) -> HostError {
    if status == 409 && serde_json::from_str::<Value>(body).is_ok_and(|v| v["error"] == "turn_busy")
    {
        return HostError::new(
            "turn_busy",
            "Another turn is already running on this thread.",
        );
    }
    if status == 409
        && let Some(detail) = workspace_conflict_detail(body)
    {
        return HostError::new(
            "workspace_conflict",
            format!(
                "Cloud workspace changed before upload: {detail}. Pull cloud changes or reconcile them before retrying."
            ),
        );
    }
    if status == 403
        && let Some(reason) = forbidden_reason(body)
    {
        return HostError::new(
            "cloudflare_http",
            format!("Cloud worker rejected the request (HTTP 403). {reason}"),
        );
    }
    if status == 401 || status == 403 {
        return HostError::new(
            "cloudflare_auth",
            format!(
                "Cloud worker rejected authorization (HTTP {status}). Reconnect Cloudflare in Settings -> Agents to refresh the worker token."
            ),
        );
    }
    let snippet: String = body.trim().chars().take(240).collect();
    let msg = if snippet.is_empty() {
        format!("POST {url} returned status {status}")
    } else {
        format!("POST {url} returned status {status}: {snippet}")
    };
    HostError::new("cloudflare_http", msg)
}

fn parse_stream_turn(body: &str) -> Result<TurnRes, HostError> {
    let mut saw_sse_line = false;
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with(':') {
            saw_sse_line = true;
            continue;
        }
        let Some(data) = trimmed.strip_prefix("data:") else {
            continue;
        };
        saw_sse_line = true;
        let Ok(value) = serde_json::from_str::<Value>(data.trim()) else {
            continue;
        };
        match value.get("type").and_then(Value::as_str) {
            Some("done") => {
                let turn = value.get("turn").cloned().unwrap_or(Value::Null);
                return serde_json::from_value(turn)
                    .map_err(|error| HostError::new("cloudflare_decode", error.to_string()));
            }
            Some("error") => {
                let msg = value
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("Cloudflare turn failed");
                return Err(HostError::new("cloudflare_turn", msg));
            }
            _ => {}
        }
    }
    if saw_sse_line || body.trim().is_empty() {
        return Err(HostError::new(
            "cloudflare_stream_incomplete",
            "Cloud turn stream closed before completion",
        ));
    }
    serde_json::from_str(body)
        .map_err(|error| HostError::new("cloudflare_decode", error.to_string()))
}

pub(crate) async fn set_loop_phase<H: Host>(host: &H, session_id: &str, detail: &str) {
    set_loop_status(host, session_id, true, Some(detail)).await;
    let _ = emit_updated(host).await;
}

async fn set_loop_status<H: Host>(host: &H, session_id: &str, running: bool, detail: Option<&str>) {
    let mut status = json!({
        "running": running,
        "step": 0,
        "detail": detail
    });
    if running {
        status["starting_until_ms"] = json!(crate::release::now_ms() + 15_000);
    }
    let _ = store::put(host, "loop_status", session_id, &status).await;
}

async fn read_attachment(
    host: &impl Host,
    req: nacho_contracts::file_store::ReadOutputFileReq,
) -> Result<Value, HostError> {
    let config = load_config(host).await?;
    let root = profile_sync::outputs::root(host, &req.session_id).await?;
    if !crate::decisions::safe_session_id(&root) || !crate::decisions::safe_session_id(&req.session_id) {
        return Err(HostError::new("invalid_request", "Invalid attachment session"));
    }
    let method = format!("service/{}/read_attachment", services::TOOLS);
    let value: Value = post_json(host, &config, &worker_endpoint(&config, &root, &method), &req).await?;
    if let Some(url) = value["download_url"].as_str() {
        let prefix = format!("{}/attachments/v1/", config.worker_url.trim_end_matches('/'));
        if !url.starts_with(&prefix) || !url.starts_with("https://") {
            return Err(HostError::new("invalid_response", "Unexpected attachment origin"));
        }
    }
    Ok(value)
}

async fn followups_call<H: Host>(
    host: &H,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    let session_id = input
        .get("session_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| HostError::new("invalid_request", "missing session_id"))?
        .to_owned();
    if method == "followups_read" {
        let list = crate::followups_cache::read(host, &session_id).await;
        return encode(&list);
    }
    let config = load_config(host).await?;
    if matches!(input["op"]["op"].as_str(), Some("add" | "edit"))
        && let Some(files) = input["op"].get("attachments")
    {
        let files: Vec<_> = decode(files.clone())?;
        crate::input_files::stage(host, &config, &session_id, &files).await?;
    }
    let action = format!("service/{}/{method}", services::LOOP);
    let url = logical_endpoint(host, &config, &session_id, &action).await?;
    let value = post_json::<_, _, Value>(host, &config, &url, &input).await?;
    let applied = decode::<FollowUpApplyRes>(value.clone())?;
    if applied.session_id != session_id {
        return Err(HostError::new(
            "invalid_response",
            "Queue belongs to a different thread",
        ));
    }
    crate::followups_cache::store_apply(host, &applied).await;
    if applied.started {
        profile_sync::adopt_orphaned(host, &config, &session_id).await;
    }
    Ok(value)
}

async fn steer(host: &impl Host, request: SteerReq) -> Result<Value, HostError> {
    let config = load_config(host).await?;
    crate::input_files::stage(host, &config, &request.session_id, &request.attachments).await?;
    let action = format!("service/{}/steer", services::LOOP);
    let url = logical_endpoint(host, &config, &request.session_id, &action).await?;
    post_json(host, &config, &url, &request).await
}

async fn resume<H: Host>(host: &H, request: ResumeReq) -> Result<Value, HostError> {
    let config = load_config(host).await?;
    let turn_guard = cancel::begin_local_turn(&request.session_id);
    set_loop_phase(host, &request.session_id, "Resuming in Cloud...").await;
    let result = post_stream(host, &config, &request.session_id, "resume", &request)
        .await
        .and_then(|res| res.ok_or_else(|| HostError::new("resume", "Missing turn")));
    if let Err(ref error) = result
        && error.code == "turn_busy"
    {
        drop(turn_guard);
        profile_sync::busy(host, &config, &request.session_id).await;
        return Err(error.clone());
    }
    if let Ok((ref turn, caught_up)) = result
        && matches!(turn.phase, LoopPhase::PendingExternal { .. })
    {
        drop(turn_guard);
        return handoff_external_recovery(host, &config, &request.session_id, turn, caught_up)
            .await;
    }
    finish_local_writer(host, &config, &request.session_id, turn_guard).await;
    let replay = sync_events_if_needed(host, &config, &request.session_id, &result).await;
    let (response, _) = result?;
    replay?;
    emit_updated(host).await?;
    encode(&response)
}

async fn remote_cursor<H: Host>(host: &H, url: &str, root: &str) -> u64 {
    let key = json!([url, root]).to_string();
    store::get::<u64, _>(host, "remote_event_cursor", &key)
        .await
        .ok()
        .flatten()
        .unwrap_or_default()
}

pub(crate) async fn sync_remote_events<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session_id: &str,
) -> Result<(), HostError> {
    let root = profile_sync::root_session_id(host, session_id).await?;
    let url = worker_endpoint(config, &root, "events");
    let req = nacho_contracts::http::SessionReplayReq {
        session_id: root.clone(),
        url: url.clone(),
        headers: auth_headers(config),
    };
    let mut previous = remote_cursor(host, &url, &root).await;
    for _ in 0..256 {
        let out = host
            .call(services::HTTP, "replay_session", encode(&req)?)
            .await?;
        if out["caught_up"] == true {
            break;
        }
        let next = remote_cursor(host, &url, &root).await;
        if next <= previous {
            break;
        }
        previous = next;
    }
    Ok(())
}

pub(crate) async fn logical_endpoint<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session_id: &str,
    action: &str,
) -> Result<String, HostError> {
    let root = profile_sync::root_session_id(host, session_id).await?;
    Ok(worker_endpoint(config, &root, action))
}

async fn device_identity(
    host: &impl Host,
    caller: Caller,
    input: Value,
) -> Result<Value, HostError> {
    if !caller.is_host {
        return Err(HostError::new(
            "forbidden_caller",
            "Only the host can inspect device identity.",
        ));
    }
    let Some(config) = stored_config(host).await? else {
        return Ok(json!({"enrolled":false,"device_id":null,"worker_url":null,"account":null}));
    };
    if config.enrolled()
        && input.get("api_token").is_some()
        && input["api_token"].as_str() != config.api_token.as_deref()
    {
        return Err(HostError::new(
            "identity_mismatch",
            "Stored login does not match this device.",
        ));
    }
    Ok(
        json!({"enrolled":config.enrolled(),"device_id":config.device_id,"worker_url":config.worker_url,"account":config.account}),
    )
}

pub(crate) async fn stored_config<H: Host>(
    host: &H,
) -> Result<Option<CloudflareConfig>, HostError> {
    store::get(host, NAMESPACE, CONFIG_KEY).await
}

pub(crate) async fn load_config<H: Host>(host: &H) -> Result<CloudflareConfig, HostError> {
    let config = stored_config(host).await?.ok_or_else(unconfigured)?;
    if !config.enrolled() {
        return Err(HostError::new(
            "cloudflare_unconfigured",
            ENROLLMENT_REQUIRED,
        ));
    }
    Ok(config)
}

pub(crate) fn worker_endpoint(config: &CloudflareConfig, session_id: &str, action: &str) -> String {
    format!(
        "{}/sessions/{session_id}/{action}",
        config.worker_url.trim_end_matches('/')
    )
}

pub(crate) fn auth_headers(config: &CloudflareConfig) -> BTreeMap<String, String> {
    let mut headers = BTreeMap::new();
    if let Some(token) = config.api_token.as_deref().filter(|_| config.enrolled()) {
        headers.insert("authorization".to_owned(), format!("Bearer {token}"));
    }
    headers
}

pub(crate) const COMPUTE_STATUS_TIMEOUT_MS: u64 = 6_000;
pub(crate) const CHANGES_TIMEOUT_MS: u64 = 10_000;

pub(crate) fn get_timeout_ms(url: &str) -> Option<u64> {
    let path = url.split('?').next().unwrap_or(url);
    if path.ends_with("/compute/status") {
        return Some(COMPUTE_STATUS_TIMEOUT_MS);
    }
    if path.ends_with("/changes") {
        return Some(CHANGES_TIMEOUT_MS);
    }
    None
}

fn post_timeout_ms(url: &str, body: &str) -> u64 {
    if url
        .split(['?', '#'])
        .next()
        .is_some_and(|path| path.ends_with("/attachments"))
    {
        return 300_000;
    }
    if url.ends_with("/pool/manage") {
        let request = serde_json::from_str::<Value>(body).unwrap_or_default();
        if !matches!(
            request["method"].as_str(),
            Some("list" | "peek_endpoint" | "refresh")
        ) {
            return 600_000;
        }
    }
    60_000
}

pub(crate) async fn post_json_raw<H, Req>(
    host: &H,
    config: &CloudflareConfig,
    url: &str,
    request: &Req,
) -> Result<HttpResponse, HostError>
where
    H: Host,
    Req: Serialize,
{
    let body = serde_json::to_string(request)
        .map_err(|error| HostError::new("serialize", error.to_string()))?;
    let mut headers = auth_headers(config);
    headers.insert("content-type".to_owned(), "application/json".to_owned());
    let http_request = HttpRequest {
        method: "POST".to_owned(),
        url: url.to_owned(),
        headers,
        timeout_ms: Some(post_timeout_ms(url, &body)),
        body: Some(body),
    };
    let response: HttpResponse = call_json(host, services::HTTP, "request", &http_request).await?;
    report_http_status(host, config, response.status).await;
    Ok(response)
}

pub(crate) async fn post_json<H, Req, Res>(
    host: &H,
    config: &CloudflareConfig,
    url: &str,
    request: &Req,
) -> Result<Res, HostError>
where
    H: Host,
    Req: Serialize,
    Res: DeserializeOwned,
{
    let response = post_json_raw(host, config, url, request).await?;
    if !(200..300).contains(&response.status) {
        return Err(http_status_error(url, response.status, &response.body));
    }
    serde_json::from_str(&response.body)
        .map_err(|error| HostError::new("cloudflare_decode", error.to_string()))
}

struct TargetState {
    readiness: RuntimeReadiness,
    status_detail: Option<String>,
    deploy_plan: Option<RuntimeDeployPlan>,
    inventory: Option<RuntimeDeploymentInventory>,
}

async fn register_target<H: Host>(
    host: &H,
    readiness: RuntimeReadiness,
    status_detail: Option<String>,
) -> Result<(), HostError> {
    register_target_state(
        host,
        TargetState {
            readiness,
            status_detail,
            deploy_plan: None,
            inventory: None,
        },
    )
    .await
}

pub(crate) async fn register_target_full<H: Host>(
    host: &H,
    readiness: RuntimeReadiness,
    status_detail: Option<String>,
    deploy_plan: Option<RuntimeDeployPlan>,
    inventory: Option<RuntimeDeploymentInventory>,
) -> Result<(), HostError> {
    register_target_state(
        host,
        TargetState {
            readiness,
            status_detail,
            deploy_plan,
            inventory,
        },
    )
    .await
}

async fn register_target_state<H: Host>(host: &H, state: TargetState) -> Result<(), HostError> {
    let capabilities = stored_config(host)
        .await
        .ok()
        .flatten()
        .and_then(|config| config.observed)
        .map(|observed| observed.capabilities)
        .unwrap_or_default();
    let target = target(state, capabilities);
    let request = RegisterRuntimeReq { target };
    call_void(host, services::RUNTIMES, "register", &request).await
}

pub(crate) fn authorize_proxy(
    caller: Option<&str>,
    method: &str,
    input: &Value,
) -> Result<(), HostError> {
    if method == "integration_settings"
        && input["action"].as_str().is_some_and(|action| {
            matches!(
                action
                    .trim()
                    .replace('_', "-")
                    .to_ascii_lowercase()
                    .as_str(),
                "api-request" | "sync-hook" | "pull-hook"
            )
        })
        && caller != Some("nacho.github")
    {
        return Err(HostError::new(
            "forbidden_caller",
            "Only the GitHub plugin can forward GitHub API requests.",
        ));
    }
    Ok(())
}

async fn integration_settings_request<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    req: &IntegrationSettingsReq,
    url: &str,
) -> Result<HttpResponse, HostError> {
    let status_action = matches!(
        req.action.trim().to_ascii_lowercase().as_str(),
        "" | "status" | "get"
    );
    let mut headers = auth_headers(config);
    let (method, body) = if status_action {
        ("GET", None)
    } else {
        headers.insert("content-type".to_owned(), "application/json".to_owned());
        (
            "POST",
            Some(
                serde_json::to_string(&json!({
                    "integration": "github",
                    "action": req.action,
                    "payload": req.payload,
                }))
                .map_err(|error| HostError::new("serialize", error.to_string()))?,
            ),
        )
    };
    let request = HttpRequest {
        method: method.to_owned(),
        url: url.to_owned(),
        headers,
        body,
        timeout_ms: Some(15_000),
    };
    call_json(host, services::HTTP, "request", &request).await
}

async fn integration_settings<H: Host>(
    host: &H,
    req: IntegrationSettingsReq,
) -> Result<Value, HostError> {
    if req.integration.trim() != "github" {
        return Err(HostError::new(
            "unsupported_integration",
            "This runtime only supports GitHub integration settings.",
        ));
    }
    let config = load_config(host).await?;
    let url = format!(
        "{}/ui/integrations/github",
        config.worker_url.trim_end_matches('/')
    );
    let status_action = matches!(
        req.action.trim().to_ascii_lowercase().as_str(),
        "" | "status" | "get"
    );
    let response = integration_settings_request(host, &config, &req, &url).await?;
    report_http_status(host, &config, response.status).await;
    let parsed = serde_json::from_str::<Value>(&response.body).unwrap_or(Value::Null);
    if !(200..300).contains(&response.status) {
        let message = parsed["message"]
            .as_str()
            .or_else(|| parsed["error"].as_str())
            .unwrap_or("Cloud GitHub settings request failed.")
            .to_owned();
        return encode(&IntegrationSettingsRes {
            ok: false,
            message: Some(message),
            data: Some(parsed),
        });
    }
    if !status_action
        && !matches!(
            req.action.as_str(),
            "api-request" | "sync-hook" | "pull-hook"
        )
    {
        let _ = emit_updated(host).await;
    }
    encode(&IntegrationSettingsRes {
        ok: true,
        message: None,
        data: Some(parsed),
    })
}

pub(crate) async fn set_default<H: Host>(host: &H, runtime_id: &str) -> Result<(), HostError> {
    let request = SetDefaultRuntimeReq {
        runtime_id: runtime_id.to_owned(),
    };
    call_void(host, services::RUNTIMES, "set_default", &request).await
}

pub(crate) async fn emit_updated<H: Host>(host: &H) -> Result<(), HostError> {
    let data = json!({ "kind": "runtime", "id": RUNTIME_ID });
    host.emit(topics::UI_UPDATED, data).await
}

pub(crate) async fn emit_sidebar_slots_updated<H: Host>(host: &H) {
    let _ = host.emit(topics::UPDATES_CHANGED, Value::Null).await;
}

fn target(state: TargetState, mut capabilities: Vec<String>) -> RuntimeTarget {
    if !capabilities
        .iter()
        .any(|cap| cap == CAPABILITY_REMOTE_WORKSPACE)
    {
        capabilities.push(CAPABILITY_REMOTE_WORKSPACE.into());
    }
    RuntimeTarget {
        id: RUNTIME_ID.to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        label: "Cloud".to_owned(),
        icon: "cloud".to_owned(),
        description: "Remote durable threads with cloud sandboxes and agents".to_owned(),
        connection_id: Some("cloudflare".to_owned()),
        priority: 100,
        enabled: true,
        readiness: state.readiness,
        status_detail: state.status_detail,
        connect_action: Some("preview_deploy".to_owned()),
        connect_label: Some("Review & deploy".to_owned()),
        disconnect_action: Some("sign_out".to_owned()),
        deploy_plan: state.deploy_plan,
        inventory: state.inventory,
        capabilities,
    }
}

fn done(data: Value) -> UiActionRes {
    UiActionRes {
        ok: true,
        message: None,
        data,
    }
}

fn failed(message: String) -> UiActionRes {
    UiActionRes {
        ok: false,
        message: Some(message),
        data: Value::Null,
    }
}

fn unconfigured() -> HostError {
    HostError::new(
        "cloudflare_unconfigured",
        "Sign in with Cloudflare or switch this thread to This machine",
    )
}

fn unknown(service: &str, method: &str) -> HostError {
    HostError::new(
        "unknown_method",
        format!("unsupported call {service}.{method}"),
    )
}
