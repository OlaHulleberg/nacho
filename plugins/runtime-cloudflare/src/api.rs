use std::collections::BTreeMap;

use nacho_contracts::accounts::UnregisterAccountReq;
use nacho_contracts::agent::{LoopPhase, ResumeReq, RunTurnReq, TurnRes};
use nacho_contracts::http::{HttpRequest, HttpResponse, HttpStreamReq};
use nacho_contracts::runtime::{
    ComputeSessionReq, RegisterRuntimeReq, RemoteGitDiffReq, RuntimeAuthPrompt, RuntimeDeployPlan,
    RuntimeDeploymentInventory, RuntimeReadiness, RuntimeTarget, SetDefaultRuntimeReq,
    UnregisterRuntimeReq,
};
use nacho_contracts::services;
use nacho_contracts::session::{AppendEventReq, GetEventsReq, GetEventsRes};
use nacho_contracts::storage::KvDeleteReq;
use nacho_contracts::timer::CancelOwnerTimersReq;
use nacho_contracts::topics;
use nacho_contracts::ui::{UiActionReq, UiActionRes, UiSlotUpdatedEvent, UiSurface};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::auth;
use crate::cancel;
use crate::host::{Host, HostError, call_json, call_void, decode, encode, join2};
use crate::inventory;
use crate::manifest::{
    CLEAR_UPDATE_NOTICE_TOPIC, CONFIG_KEY, ID, INVENTORY_KEY, LOCAL, NAMESPACE, RUNTIME_ID,
    SERVICE, SIDEBAR_FOOTER_COMPACT_SLOT, SIDEBAR_FOOTER_SLOT, SIDEBAR_UPDATES_COMPACT_ID,
    SIDEBAR_UPDATES_ID, UI_SHELL_SERVICE, UPDATE_UI_KEY,
};
use crate::provision;
use crate::sidebar_ui;
use crate::store;
use crate::sync;
use crate::update;

#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub(crate) struct CloudflareConfig {
    pub account: String,
    pub worker_url: String,
    #[serde(default)]
    pub api_token: Option<String>,
    #[serde(default)]
    pub worker_api: u32,
}

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    unregister_account(host).await;
    register_sidebar_slot(host, SIDEBAR_UPDATES_ID, SIDEBAR_FOOTER_SLOT, 15).await;
    register_sidebar_slot(
        host,
        SIDEBAR_UPDATES_COMPACT_ID,
        SIDEBAR_FOOTER_COMPACT_SLOT,
        15,
    )
    .await;
    update::reset_stale_updating(host).await;
    match store::get::<CloudflareConfig, _>(host, NAMESPACE, CONFIG_KEY).await? {
        Some(config) => mount_connected(host, config).await,
        None => register_target(host, RuntimeReadiness::NeedsAuth, None).await,
    }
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

async fn register_sidebar_slot<H: Host>(host: &H, id: &str, slot: &str, priority: i32) {
    let req = json!({
        "id": id,
        "plugin_id": ID,
        "service": SERVICE,
        "slot": slot,
        "priority": priority,
        "scoped_invalidation": true
    });
    let _ = call_void(host, UI_SHELL_SERVICE, "register_slot_provider", &req).await;
}

pub(crate) async fn handle_event<H: Host>(host: &H, topic: &str) -> Result<(), HostError> {
    if topic == CLEAR_UPDATE_NOTICE_TOPIC {
        update::handle_clear_notice(host).await?;
    }
    Ok(())
}

async fn mount_connected<H: Host>(host: &H, config: CloudflareConfig) -> Result<(), HostError> {
    let mut cached = store::get::<RuntimeDeploymentInventory, _>(host, NAMESPACE, INVENTORY_KEY)
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| inventory::baseline_inventory(&config));
    inventory::sync_update_state(&mut cached, &config);
    register_ready_inventory(host, &config, cached).await
}

pub(crate) async fn register_ready_inventory<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    inv: RuntimeDeploymentInventory,
) -> Result<(), HostError> {
    let detail = if inv.update_available {
        format!("Connected ({}) · Update available", config.account)
    } else {
        format!("Connected ({})", config.account)
    };
    register_target_full(
        host,
        RuntimeReadiness::Ready,
        Some(detail),
        None,
        Some(inv),
    )
    .await
}

pub(crate) async fn dispatch<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if service != SERVICE {
        return Err(unknown(service, method));
    }
    if method == "render_ui" {
        return render_ui(host, &input).await;
    }
    if method == "ui_action" {
        return ui_action(host, decode(input)?).await;
    }
    if let Some(res) = dispatch_lifecycle(host, method, &input).await? {
        return encode(&res);
    }
    dispatch_runtime(host, method, input).await
}

async fn dispatch_lifecycle<H: Host>(
    host: &H,
    method: &str,
    payload: &Value,
) -> Result<Option<UiActionRes>, HostError> {
    let res = match method {
        "preview_deploy" => preview_deploy(host).await?,
        "confirm_deploy" => confirm_deploy(host).await?,
        "cancel_deploy" => cancel_deploy(host).await?,
        "submit_auth_callback" => submit_auth_callback_with_url(host, payload, None).await?,
        "cancel_auth" => cancel_auth(host).await?,
        "refresh_deployments" => refresh_deployments(host).await?,
        "update_worker" => update::run_update_worker(host).await?,
        "dismiss_worker_update" => update::dismiss_worker_update(host).await?,
        "sleep_all" => sleep_all(host).await?,
        "sign_in" => sign_in(host).await?,
        "sign_out" => sign_out(host).await?,
        "skip" => skip(host).await?,
        "reset_onboarding" => reset_onboarding(host).await?,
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
        "run_turn" => run_turn(host, decode(input)?).await,
        "resume" => resume(host, decode(input)?).await,
        "cancel_turn" => cancel::cancel_turn(host, decode(input)?).await,
        "turn_status" => cancel::turn_status(host, decode(input)?).await,
        "compute_status" => compute_status(host, decode(input)?).await,
        "sleep_compute" => sleep_compute(host, decode(input)?).await,
        "pull_changes" => pull_changes(host, decode(input)?).await,
        "remote_git_status" => remote_git_status(host, decode(input)?).await,
        "remote_git_diff" => remote_git_diff(host, decode(input)?).await,
        _ => Err(unknown(SERVICE, method)),
    }
}

async fn ui_action<H: Host>(host: &H, request: UiActionReq) -> Result<Value, HostError> {
    let response = match dispatch_lifecycle(host, &request.action_id, &request.payload).await? {
        Some(res) => res,
        None => failed(format!("unsupported action {}", request.action_id)),
    };
    encode(&response)
}

async fn render_ui<H: Host>(host: &H, input: &Value) -> Result<Value, HostError> {
    let slot = input
        .get("slot")
        .and_then(Value::as_str)
        .unwrap_or(SIDEBAR_FOOTER_SLOT);
    let Ok(config) = load_config(host).await else {
        return Ok(Value::Null);
    };
    let state = update::load_update_state(host).await;
    if slot == SIDEBAR_FOOTER_COMPACT_SLOT {
        let Some(root) =
            sidebar_ui::render_compact_strip(&config, &state, provision::REQUIRED_WORKER_API)
        else {
            return Ok(Value::Null);
        };
        return encode(&UiSurface {
            id: SIDEBAR_UPDATES_COMPACT_ID.to_owned(),
            plugin_id: ID.to_owned(),
            service: SERVICE.to_owned(),
            priority: 15,
            root,
        });
    }
    if slot == SIDEBAR_FOOTER_SLOT {
        let Some(root) =
            sidebar_ui::render_sidebar_strip(&config, &state, provision::REQUIRED_WORKER_API)
        else {
            return Ok(Value::Null);
        };
        return encode(&UiSurface {
            id: SIDEBAR_UPDATES_ID.to_owned(),
            plugin_id: ID.to_owned(),
            service: SERVICE.to_owned(),
            priority: 15,
            root,
        });
    }
    Ok(Value::Null)
}

async fn preview_deploy<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    register_target_full(
        host,
        RuntimeReadiness::NeedsAuth,
        Some("Review resources and estimated costs before deploying".to_owned()),
        Some(inventory::deploy_plan()),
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

async fn confirm_deploy<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    sign_in(host).await
}

async fn refresh_deployments<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let Ok(mut config) = load_config(host).await else {
        return Ok(failed(
            "Connect Cloudflare first to inspect deployments.".to_owned(),
        ));
    };
    if let Some(remote_api) = update::probe_worker_api(host, &config).await
        && remote_api != config.worker_api
    {
        config.worker_api = remote_api;
        let _ = store::put(host, NAMESPACE, CONFIG_KEY, &config).await;
        emit_sidebar_slots_updated(host).await;
    }
    let inv = inventory::fetch_inventory(host, &config).await;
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
    register_target(host, RuntimeReadiness::SettingUp, Some(detail.to_owned())).await?;
    emit_updated(host).await
}

pub(crate) async fn mark_signing_in<H: Host>(host: &H) -> Result<(), HostError> {
    set_setup_phase(host, "Opening Cloudflare login...").await
}

pub(crate) async fn register_auth_prompt<H: Host>(
    host: &H,
    auth_url: String,
    error: Option<String>,
) -> Result<(), HostError> {
    register_target_state(
        host,
        TargetState {
            readiness: RuntimeReadiness::SettingUp,
            status_detail: Some("Complete sign-in in your browser".to_owned()),
            deploy_plan: None,
            auth_prompt: Some(auth::auth_prompt(auth_url, error)),
            inventory: None,
        },
    )
    .await?;
    emit_updated(host).await
}

pub(crate) async fn submit_auth_callback_with_url<H: Host>(
    host: &H,
    payload: &Value,
    active_url: Option<String>,
) -> Result<UiActionRes, HostError> {
    let Some(raw) = auth::extract_callback_input(payload) else {
        let msg = "Paste the localhost redirect URL from your browser.".to_owned();
        if let Some(url) = active_url {
            register_auth_prompt(host, url, Some(msg.clone())).await?;
        }
        return Ok(failed(msg));
    };
    if let Err(err) = auth::forward_callback(host, &raw).await {
        if let Some(url) = active_url {
            register_auth_prompt(host, url, Some(err.message.clone())).await?;
        }
        return Ok(failed(err.message));
    }
    set_setup_phase(host, "Completing Cloudflare sign-in...").await?;
    Ok(UiActionRes {
        ok: true,
        message: Some("Completing Cloudflare sign-in and deployment...".to_owned()),
        data: json!({ "callback_forwarded": true }),
    })
}

pub(crate) async fn cancel_auth<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    register_target(host, RuntimeReadiness::NeedsAuth, None).await?;
    emit_updated(host).await?;
    Ok(done(json!({ "cancelled": true })))
}

pub(crate) async fn provision_and_finish<H: Host>(
    host: &H,
    account: String,
) -> Result<UiActionRes, HostError> {
    set_setup_phase(host, "Deploying Cloudflare Worker...").await?;
    let provisioned = match provision::provision(host, account).await {
        Ok(provisioned) => provisioned,
        Err(error) => return fail(host, error.message).await,
    };
    finish_sign_in(
        host,
        CloudflareConfig {
            account: provisioned.account,
            worker_url: provisioned.worker_url,
            api_token: Some(provisioned.api_token),
            worker_api: provision::REQUIRED_WORKER_API,
        },
    )
    .await
}

#[cfg(feature = "native")]
pub(crate) async fn complete_after_login<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let account = match provision::whoami(host).await {
        Ok(Some(account)) => account,
        Ok(None) => return fail(host, "Cloudflare sign-in was not completed.".to_owned()).await,
        Err(error) => return fail(host, error.message).await,
    };
    provision_and_finish(host, account).await
}

async fn sign_in<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    mark_signing_in(host).await?;
    let account = match provision::login(host).await {
        Ok(account) => account,
        Err(error) => return fail(host, error.message).await,
    };
    provision_and_finish(host, account).await
}

async fn finish_sign_in<H: Host>(
    host: &H,
    config: CloudflareConfig,
) -> Result<UiActionRes, HostError> {
    store::put(host, NAMESPACE, CONFIG_KEY, &config).await?;
    update::clear_update_state(host).await;
    let inv = inventory::baseline_inventory(&config);
    let _ = store::put(host, NAMESPACE, INVENTORY_KEY, &inv).await;
    register_target_full(
        host,
        RuntimeReadiness::Ready,
        Some(format!("Connected ({})", config.account)),
        None,
        Some(inv),
    )
    .await?;
    emit_sidebar_slots_updated(host).await;
    emit_updated(host).await?;
    Ok(UiActionRes {
        ok: true,
        message: Some("Connected to Cloudflare".to_owned()),
        data: json!({ "account": config.account, "worker_url": config.worker_url }),
    })
}

async fn sign_out<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    for key in [CONFIG_KEY, INVENTORY_KEY, UPDATE_UI_KEY] {
        let del = KvDeleteReq {
            namespace: NAMESPACE.to_owned(),
            key: key.to_owned(),
        };
        let _ = call_void(host, services::STORAGE, "kv_delete", &del).await;
    }
    register_target(host, RuntimeReadiness::NeedsAuth, None).await?;
    set_default(host, LOCAL).await?;
    emit_sidebar_slots_updated(host).await;
    emit_updated(host).await?;
    Ok(done(json!({ "signed_out": true })))
}

async fn unregister_account<H: Host>(host: &H) {
    let req = UnregisterAccountReq {
        id: RUNTIME_ID.to_owned(),
    };
    let _ = call_void(host, services::ACCOUNTS, "unregister", &req).await;
}

pub(crate) async fn fail<H: Host>(host: &H, message: String) -> Result<UiActionRes, HostError> {
    register_target(host, RuntimeReadiness::Error, Some(message.clone())).await?;
    emit_updated(host).await?;
    Ok(failed(message))
}

async fn skip<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    set_default(host, LOCAL).await?;
    emit_updated(host).await?;
    Ok(done(Value::Null))
}

async fn reset_onboarding<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    register_target(host, RuntimeReadiness::NeedsAuth, None).await?;
    emit_updated(host).await?;
    Ok(done(Value::Null))
}

const MAX_DO_RESET_RETRIES: usize = 2;

struct StreamTurnOutcome {
    turn: TurnRes,
    needs_event_sync: bool,
}

async fn run_turn<H: Host>(host: &H, request: RunTurnReq) -> Result<Value, HostError> {
    let config = load_config(host).await?;
    let _turn_guard = cancel::begin_local_turn(&request.session_id);
    begin_turn_local(host, &request).await?;
    let config = update::ensure_worker_current(host, config, Some(&request.session_id)).await;
    let result = run_turn_synced(host, &config, &request).await;
    let was_cancelled = cancel::is_locally_cancelled(host, &request.session_id).await;
    finish_turn_local(host, &request.session_id).await;
    let (needs_events, pull_pool) = match &result {
        Ok(out) => (out.needs_event_sync, out.turn.step > 1),
        Err(_) => (true, false),
    };
    post_turn_sync(host, &config, &request.session_id, needs_events, pull_pool).await;
    match result {
        Ok(outcome) => {
            emit_updated(host).await?;
            encode(&outcome.turn)
        }
        Err(_) if was_cancelled => {
            emit_updated(host).await?;
            encode(&TurnRes {
                session_id: request.session_id,
                turn_id: 0,
                step: 0,
                phase: LoopPhase::Completed {
                    answer: "Stopped.".to_owned(),
                },
                steps_executed: 0,
            })
        }
        Err(error) => {
            record_turn_error(host, &request.session_id, &error).await?;
            Err(error)
        }
    }
}

async fn post_turn_sync<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session_id: &str,
    needs_events: bool,
    pull_pool: bool,
) {
    match (pull_pool, needs_events) {
        (true, true) => {
            join2(
                sync::pull_sandbox_pool(host, config),
                sync_remote_events(host, config, session_id),
            )
            .await;
        }
        (true, false) => sync::pull_sandbox_pool(host, config).await,
        (false, true) => sync_remote_events(host, config, session_id).await,
        (false, false) => {}
    }
}

async fn run_turn_synced<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    request: &RunTurnReq,
) -> Result<StreamTurnOutcome, HostError> {
    let (ws_res, _) = join2(
        sync::sync_project_workspace(host, config, &request.session_id),
        join2(
            sync::push_sandbox_pool(host, config, &request.session_id),
            sync::push_acp_remote(host, config, &request.session_id),
        ),
    )
    .await;
    ws_res?;
    execute_turn_with_recovery(host, config, request).await
}

async fn begin_turn_local<H: Host>(host: &H, request: &RunTurnReq) -> Result<(), HostError> {
    cancel::clear_local_cancel(host, &request.session_id).await;
    let mut payload = serde_json::Map::new();
    payload.insert("role".to_owned(), json!("user"));
    payload.insert("content".to_owned(), json!(request.prompt));
    if !request.images.is_empty() {
        payload.insert("images".to_owned(), json!(request.images));
    }
    if !request.model_config.model.trim().is_empty() {
        payload.insert(
            "model".to_owned(),
            json!({
                "provider": request.model_config.provider,
                "model": request.model_config.model,
                "reasoning_effort": request.model_config.reasoning_effort,
            }),
        );
    }
    let user_event = AppendEventReq {
        session_id: request.session_id.clone(),
        kind: "user_message".to_owned(),
        payload: Value::Object(payload),
    };
    let _ = call_void(host, services::SESSION, "append_event", &user_event).await;
    set_loop_status(host, &request.session_id, true, Some("Starting in Cloud...")).await;
    emit_updated(host).await
}

pub(crate) async fn finish_turn_local<H: Host>(host: &H, session_id: &str) {
    cancel::clear_local_cancel(host, session_id).await;
    clear_loop_stream(host, session_id).await;
    clear_exec_stream(host, session_id).await;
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
) -> Result<StreamTurnOutcome, HostError> {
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
        sync_remote_events(host, config, &request.session_id).await;
        result = post_stream(host, config, &request.session_id, "resume", &resume_req).await;
    }
    result.map(|mut outcome| {
        if attempt > 0 {
            outcome.needs_event_sync = true;
        }
        outcome
    })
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

async fn clear_loop_stream<H: Host>(host: &H, session_id: &str) {
    let req = KvDeleteReq {
        namespace: "loop_stream".to_owned(),
        key: session_id.to_owned(),
    };
    let _ = call_void(host, services::STORAGE, "kv_delete", &req).await;
}

async fn clear_exec_stream<H: Host>(host: &H, session_id: &str) {
    let req = KvDeleteReq {
        namespace: "exec_stream".to_owned(),
        key: session_id.to_owned(),
    };
    let _ = call_void(host, services::STORAGE, "kv_delete", &req).await;
}

async fn compute_status<H: Host>(
    host: &H,
    request: ComputeSessionReq,
) -> Result<Value, HostError> {
    let config = load_config(host).await?;
    encode(&sync::compute_status(host, &config, &request.session_id).await)
}

async fn sleep_compute<H: Host>(
    host: &H,
    request: ComputeSessionReq,
) -> Result<Value, HostError> {
    let config = load_config(host).await?;
    let status = sync::sleep_compute(host, &config, &request.session_id).await?;
    emit_updated(host).await?;
    encode(&status)
}

async fn pull_changes<H: Host>(
    host: &H,
    request: ComputeSessionReq,
) -> Result<Value, HostError> {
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
    encode(&sync::remote_git_status(host, &config, &request.session_id).await)
}

async fn remote_git_diff<H: Host>(
    host: &H,
    request: RemoteGitDiffReq,
) -> Result<Value, HostError> {
    let config = load_config(host).await?;
    encode(
        &sync::remote_git_diff(host, &config, &request.session_id, request.path.as_deref()).await,
    )
}

async fn post_stream<H, Req>(
    host: &H,
    config: &CloudflareConfig,
    session_id: &str,
    action: &str,
    request: &Req,
) -> Result<StreamTurnOutcome, HostError>
where
    H: Host,
    Req: Serialize,
{
    let stream_url = worker_endpoint(config, session_id, &format!("{action}/stream"));
    let fallback_url = worker_endpoint(config, session_id, action);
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
    match call_json::<_, _, HttpResponse>(host, services::HTTP, "request_stream", &stream_req).await
    {
        Ok(resp) if resp.status < 400 => parse_stream_turn(&resp.body),
        Ok(resp) if resp.status == 404 => Ok(StreamTurnOutcome {
            turn: post_json(host, config, &fallback_url, request).await?,
            needs_event_sync: true,
        }),
        Ok(resp) => Err(http_status_error(&stream_url, resp.status, &resp.body)),
        Err(err) if err.code == "unknown_method" || err.code == "unknown" => Ok(StreamTurnOutcome {
            turn: post_json(host, config, &fallback_url, request).await?,
            needs_event_sync: true,
        }),
        Err(err) => Err(err),
    }
}

fn http_status_error(url: &str, status: u16, body: &str) -> HostError {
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

fn parse_stream_turn(body: &str) -> Result<StreamTurnOutcome, HostError> {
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
                let parsed = serde_json::from_value(turn)
                    .map_err(|error| HostError::new("cloudflare_decode", error.to_string()))?;
                return Ok(StreamTurnOutcome {
                    turn: parsed,
                    needs_event_sync: false,
                });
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
    let turn = serde_json::from_str(body)
        .map_err(|error| HostError::new("cloudflare_decode", error.to_string()))?;
    Ok(StreamTurnOutcome {
        turn,
        needs_event_sync: true,
    })
}

pub(crate) async fn set_loop_phase<H: Host>(host: &H, session_id: &str, detail: &str) {
    set_loop_status(host, session_id, true, Some(detail)).await;
    let _ = emit_updated(host).await;
}

async fn set_loop_status<H: Host>(
    host: &H,
    session_id: &str,
    running: bool,
    detail: Option<&str>,
) {
    let status = json!({
        "running": running,
        "step": 0,
        "detail": detail
    });
    let _ = store::put(host, "loop_status", session_id, &status).await;
}

async fn resume<H: Host>(host: &H, request: ResumeReq) -> Result<Value, HostError> {
    let config = load_config(host).await?;
    let _turn_guard = cancel::begin_local_turn(&request.session_id);
    set_loop_phase(host, &request.session_id, "Resuming in Cloud...").await;
    let url = worker_endpoint(&config, &request.session_id, "resume");
    let result: Result<TurnRes, HostError> = post_json(host, &config, &url, &request).await;
    finish_turn_local(host, &request.session_id).await;
    sync_remote_events(host, &config, &request.session_id).await;
    let response = result?;
    emit_updated(host).await?;
    encode(&response)
}

pub(crate) async fn sync_remote_events<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session_id: &str,
) {
    let local_req = GetEventsReq {
        session_id: session_id.to_owned(),
        after_seq: 0,
        limit: None,
    };
    let existing = call_json::<_, _, GetEventsRes>(host, services::SESSION, "get_events", &local_req)
        .await
        .ok()
        .and_then(|res| res.events.last().map(|ev| ev.seq))
        .unwrap_or(0);
    let url = format!(
        "{}?after_seq={existing}",
        worker_endpoint(config, session_id, "events")
    );
    let http_req = HttpRequest {
        method: "GET".to_owned(),
        url,
        headers: auth_headers(config),
        body: None,
        timeout_ms: None,
    };
    let Ok(resp) = call_json::<_, _, HttpResponse>(host, services::HTTP, "request", &http_req).await
    else {
        return;
    };
    if resp.status >= 400 {
        return;
    }
    let Ok(remote) = serde_json::from_str::<GetEventsRes>(&resp.body) else {
        return;
    };
    for event in remote.events {
        let append = AppendEventReq {
            session_id: session_id.to_owned(),
            kind: event.kind,
            payload: event.payload,
        };
        let _ = call_void(host, services::SESSION, "append_event", &append).await;
    }
}

pub(crate) async fn load_config<H: Host>(host: &H) -> Result<CloudflareConfig, HostError> {
    let config = store::get::<CloudflareConfig, _>(host, NAMESPACE, CONFIG_KEY).await?;
    config.ok_or_else(unconfigured)
}

pub(crate) fn worker_endpoint(config: &CloudflareConfig, session_id: &str, action: &str) -> String {
    format!(
        "{}/sessions/{session_id}/{action}",
        config.worker_url.trim_end_matches('/')
    )
}

pub(crate) fn auth_headers(config: &CloudflareConfig) -> BTreeMap<String, String> {
    let mut headers = BTreeMap::new();
    if let Some(token) = config
        .api_token
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        headers.insert("authorization".to_owned(), format!("Bearer {token}"));
    }
    headers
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
    let body = serde_json::to_string(request)
        .map_err(|error| HostError::new("serialize", error.to_string()))?;
    let mut headers = auth_headers(config);
    headers.insert("content-type".to_owned(), "application/json".to_owned());
    let http_request = HttpRequest {
        method: "POST".to_owned(),
        url: url.to_owned(),
        headers,
        body: Some(body),
        timeout_ms: None,
    };
    let response: HttpResponse = call_json(host, services::HTTP, "request", &http_request).await?;
    if response.status >= 400 {
        return Err(http_status_error(url, response.status, &response.body));
    }
    serde_json::from_str(&response.body)
        .map_err(|error| HostError::new("cloudflare_decode", error.to_string()))
}

struct TargetState {
    readiness: RuntimeReadiness,
    status_detail: Option<String>,
    deploy_plan: Option<RuntimeDeployPlan>,
    auth_prompt: Option<RuntimeAuthPrompt>,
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
            auth_prompt: None,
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
            auth_prompt: None,
            inventory,
        },
    )
    .await
}

async fn register_target_state<H: Host>(host: &H, state: TargetState) -> Result<(), HostError> {
    let target = target(state);
    let request = RegisterRuntimeReq { target };
    call_void(host, services::RUNTIMES, "register", &request).await
}

async fn set_default<H: Host>(host: &H, runtime_id: &str) -> Result<(), HostError> {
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
    for slot in [SIDEBAR_FOOTER_SLOT, SIDEBAR_FOOTER_COMPACT_SLOT] {
        let event = UiSlotUpdatedEvent {
            plugin_id: Some(ID.to_owned()),
            surface_id: None,
            slot_id: Some(slot.to_owned()),
            session_id: None,
            kind: None,
        };
        if let Ok(payload) = encode(&event) {
            let _ = host.emit(topics::UI_SLOT_UPDATED, payload).await;
        }
    }
}

fn target(state: TargetState) -> RuntimeTarget {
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
        auth_prompt: state.auth_prompt,
        inventory: state.inventory,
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