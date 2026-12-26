use nacho_contracts::runtime::RuntimeReadiness;
use nacho_contracts::services;
use nacho_contracts::storage::{KvCallLease, KvComparePutReq, KvDeleteReq, KvMutation, KvPutReq};
use nacho_contracts::timer::ScheduleTimerReq;
use nacho_contracts::ui::UiActionRes;
use serde_json::{Value, json};

use crate::api::{
    self, CloudflareConfig, emit_sidebar_slots_updated, emit_updated, load_config,
    register_ready_inventory,
};
use crate::host::{Host, HostError, call_json, call_void};
use crate::manifest::{
    CLEAR_UPDATE_NOTICE_TOPIC, CONFIG_KEY, ID, INVENTORY_KEY, NAMESPACE, UPDATE_UI_KEY,
};
use crate::provision::{self, REQUIRED_WORKER_API};
use crate::sidebar_ui::{WorkerUpdatePhase, WorkerUpdateState};
use crate::store;

pub(crate) const UPDATE_TIMEOUT_MS: u64 = 600_000;
pub(crate) const TIMEOUT_MESSAGE: &str = "Worker update timed out. Check the deployment and retry.";
const ACTIVE_UPDATE: &str = "active_worker_update";
const CLEAR_NOTICE_DELAY_MS: u64 = 6_000;
const MAX_SIDEBAR_ERROR_CHARS: usize = 96;
pub(crate) const MISSING_CLI_MESSAGE: &str = "Waiting for a device signed in to Cloudflare CLI";

pub(crate) fn lacks_local_deploy_cli(code: &str) -> bool {
    matches!(
        code,
        "cloudflare_cli" | "cloudflare_auth" | "cloudflare_account"
    )
}

pub(crate) async fn load_update_state<H: Host>(host: &H) -> WorkerUpdateState {
    let mut state: WorkerUpdateState = store::get(host, NAMESPACE, UPDATE_UI_KEY)
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    if state.phase == WorkerUpdatePhase::Updating {
        let expired = state
            .expires_at_ms
            .is_some_and(|at| at <= crate::release::now_ms());
        let owner = store::get::<bool, _>(host, NAMESPACE, ACTIVE_UPDATE).await;
        if expired || matches!(owner, Ok(None)) {
            state.phase = WorkerUpdatePhase::Failed;
            let message = if expired {
                TIMEOUT_MESSAGE
            } else {
                "Worker update interrupted. Check now to verify the deployed build."
            };
            state.message = Some(message.into());
        }
    }
    state
}

pub(crate) async fn save_update_state<H: Host>(
    host: &H,
    state: &WorkerUpdateState,
) -> Result<(), HostError> {
    store::put(host, NAMESPACE, UPDATE_UI_KEY, state).await
}

pub(crate) async fn clear_update_state<H: Host>(host: &H) {
    store::delete(host, NAMESPACE, UPDATE_UI_KEY).await;
}

async fn exclusive(
    host: &impl Host,
    operation: impl Future<Output = Result<UiActionRes, HostError>>,
) -> Result<UiActionRes, HostError> {
    let mut claim = KvMutation::ephemeral(KvComparePutReq {
        write: KvPutReq {
            namespace: NAMESPACE.into(),
            key: ACTIVE_UPDATE.into(),
            value: Value::Bool(true),
        },
        expected: None,
    });
    claim.lease = Some(KvCallLease {
        on_drop: Some(CLEAR_UPDATE_NOTICE_TOPIC.into()),
        ..Default::default()
    });
    let acquired: bool = call_json(host, services::STORAGE, "kv_compare_put", &claim).await?;
    if !acquired {
        return Ok(UiActionRes {
            ok: true,
            message: Some("Worker update already in progress.".into()),
            data: json!({"deferred_busy":true}),
        });
    }
    let result = operation.await;
    let release = KvMutation::ephemeral(KvDeleteReq {
        namespace: NAMESPACE.into(),
        key: ACTIVE_UPDATE.into(),
    });
    let _ = call_void(host, services::STORAGE, "kv_delete", &release).await;
    result
}

pub(crate) async fn mark_updating<H: Host>(host: &H) {
    let state = WorkerUpdateState {
        phase: WorkerUpdatePhase::Updating,
        expires_at_ms: Some(crate::release::now_ms() + UPDATE_TIMEOUT_MS as i64),
        message: None,
        ..Default::default()
    };
    let _ = save_update_state(host, &state).await;
    refresh_registered_inventory(host, None).await;
    schedule_clear_notice(host, UPDATE_TIMEOUT_MS).await;
    emit_sidebar_slots_updated(host).await;
}

pub(crate) async fn mark_succeeded<H: Host>(host: &H) {
    let state = WorkerUpdateState {
        phase: WorkerUpdatePhase::Succeeded,
        message: None,
        ..Default::default()
    };
    let _ = save_update_state(host, &state).await;
    schedule_clear_notice(host, CLEAR_NOTICE_DELAY_MS).await;
    emit_sidebar_slots_updated(host).await;
}

pub(crate) async fn mark_failed<H: Host>(host: &H, error: &str) {
    let state = WorkerUpdateState {
        phase: WorkerUpdatePhase::Failed,
        message: Some(truncate_error(error)),
        ..Default::default()
    };
    let _ = save_update_state(host, &state).await;
    emit_sidebar_slots_updated(host).await;
}

async fn mark_deferred<H: Host>(host: &H, reason: &str) {
    let state = WorkerUpdateState {
        phase: WorkerUpdatePhase::Idle,
        message: Some(truncate_error(reason)),
        ..Default::default()
    };
    let _ = save_update_state(host, &state).await;
}

pub(crate) async fn dismiss_worker_update<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let mut state = load_update_state(host).await;
    state.phase = WorkerUpdatePhase::Idle;
    state.message = None;
    if let Ok(config) = load_config(host).await
        && config.available.is_some()
    {
        state.dismissed_required_api = Some(REQUIRED_WORKER_API);
    }
    save_update_state(host, &state).await?;
    emit_sidebar_slots_updated(host).await;
    let _ = emit_updated(host).await;
    Ok(UiActionRes {
        ok: true,
        message: None,
        data: json!({ "dismissed": true }),
    })
}

pub(crate) async fn handle_clear_notice<H: Host>(host: &H) -> Result<(), HostError> {
    let mut state = load_update_state(host).await;
    if state.phase == WorkerUpdatePhase::Failed && state.expires_at_ms.is_some() {
        refresh_registered_inventory(host, None).await;
        emit_sidebar_slots_updated(host).await;
    }
    if state.phase == WorkerUpdatePhase::Succeeded {
        state.phase = WorkerUpdatePhase::Idle;
        state.message = None;
        save_update_state(host, &state).await?;
        emit_sidebar_slots_updated(host).await;
        let _ = emit_updated(host).await;
    }
    Ok(())
}

async fn schedule_clear_notice<H: Host>(host: &H, delay_ms: u64) {
    let req = ScheduleTimerReq {
        timer_id: Some("nacho.runtime.cloudflare.clear-update-notice".to_owned()),
        delay_ms,
        topic: CLEAR_UPDATE_NOTICE_TOPIC.to_owned(),
        payload: json!({}),
        owner_plugin_id: ID.to_owned(),
    };
    let _ = call_void(host, services::TIMER, "schedule", &req).await;
}

async fn check_release<H: Host>(host: &H, config: &mut CloudflareConfig) -> Result<(), HostError> {
    let account_id = crate::identity::resolve_saved_account(host, config).await?;
    config.account_id = Some(account_id.clone());
    let health_req =
        crate::release::health_request(config, 5_000).ok_or_else(crate::release::unavailable)?;
    let prepared = crate::deploy::prepare_sums(host).await?;
    let (health_res, sums_res) =
        crate::deploy::parallel_http_pair(host, health_req, prepared.request.clone()).await;
    let observed = health_res.ok().and_then(crate::release::parse_health);
    crate::rollout::Record::observe_with_probe(host, config, observed).await?;
    let sums_resp = sums_res
        .map_err(|_| HostError::new("cloudflare_bundle", "Worker release download failed."))?;
    let bundle =
        crate::deploy::finish_verified_release(host, &account_id, prepared, sums_resp).await?;
    config.available = crate::rollout::Record::negotiate(host, config, &account_id, bundle.target)
        .await?
        .map(|record| record.target.release);
    Ok(())
}

async fn shell_unavailable(host: &impl Host) -> bool {
    let Ok(status) = host
        .call(services::KERNEL_CONTROL, "status", Value::Null)
        .await
    else {
        return false;
    };
    status["active_services"]
        .as_array()
        .is_some_and(|services| {
            !services
                .iter()
                .any(|service| service == services::SHELL_LOCAL)
        })
}

fn deferred_check() -> UiActionRes {
    UiActionRes {
        ok: true,
        message: Some(MISSING_CLI_MESSAGE.into()),
        data: json!({"deferred_cli":true}),
    }
}

pub(crate) async fn check_worker<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    if shell_unavailable(host).await {
        return Ok(deferred_check());
    }
    exclusive(host, check(host)).await
}

async fn check<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let mut config = load_config(host).await?;
    config.available = None;
    let result = check_release(host, &mut config).await;
    let state = load_update_state(host).await;
    if let Err(error) = &result {
        mark_failed(host, &error.message).await;
    } else if config.available.is_none() || state.phase != WorkerUpdatePhase::Idle {
        clear_update_state(host).await;
    }
    persist_ready(host, &config).await?;
    emit_sidebar_slots_updated(host).await;
    let message = match &result {
        Err(error) => error.message.clone(),
        Ok(()) if config.available.is_some() => {
            "A compatible Worker update is available.".to_owned()
        }
        Ok(()) => "Cloudflare Worker already current.".to_owned(),
    };
    let error_code = result.as_ref().err().map(|error| error.code.clone());
    let mut data = json!({ "available": config.available });
    if let Some(code) = error_code {
        data["error_code"] = json!(code);
    }
    Ok(UiActionRes {
        ok: result.is_ok(),
        message: Some(message),
        data,
    })
}

pub(crate) async fn run_update_worker<H: Host>(
    host: &H,
    interactive: bool,
) -> Result<UiActionRes, HostError> {
    run_with_start(host, interactive, || {}).await
}

pub(crate) async fn run_with_start(
    host: &impl Host,
    interactive: bool,
    started: impl FnOnce(),
) -> Result<UiActionRes, HostError> {
    if !interactive && shell_unavailable(host).await {
        return Ok(deferred_check());
    }
    exclusive(host, apply(host, interactive, started)).await
}

async fn apply(
    host: &impl Host,
    interactive: bool,
    started: impl FnOnce(),
) -> Result<UiActionRes, HostError> {
    let Ok(config) = load_config(host).await else {
        return Ok(UiActionRes {
            ok: false,
            message: Some("Connect Cloudflare first to update the worker.".to_owned()),
            data: Value::Null,
        });
    };
    mark_updating(host).await;
    started();
    match deploy_and_persist(host, config.clone(), interactive).await {
        Ok(updated) => Ok(UiActionRes {
            ok: true,
            message: Some(
                if updated.changed {
                    "Cloudflare Worker updated"
                } else {
                    "Cloudflare Worker already current"
                }
                .to_owned(),
            ),
            data: json!({
                "worker_url": updated.config.worker_url,
                "changed": updated.changed,
                "worker_api": updated.config.worker_api,
            }),
        }),
        Err(err) => apply_error(host, &config, interactive, err).await,
    }
}

async fn apply_error(
    host: &impl Host,
    config: &CloudflareConfig,
    interactive: bool,
    err: HostError,
) -> Result<UiActionRes, HostError> {
    if matches!(
        err.code.as_str(),
        crate::rollout::BUSY | crate::rollout::CANCELLED
    ) {
        let key = if err.code == crate::rollout::CANCELLED {
            "cancelled"
        } else {
            "deferred_busy"
        };
        mark_deferred(host, &err.message).await;
        refresh_registered_inventory(host, Some(config)).await;
        emit_sidebar_slots_updated(host).await;
        return Ok(UiActionRes {
            ok: true,
            message: Some(err.message),
            data: json!({ key: true }),
        });
    }
    if !interactive && lacks_local_deploy_cli(&err.code) {
        mark_deferred(host, MISSING_CLI_MESSAGE).await;
        refresh_registered_inventory(host, Some(config)).await;
        emit_sidebar_slots_updated(host).await;
    } else {
        restore_after_failed_update(host, config, &err.message).await;
    }
    Ok(UiActionRes {
        ok: false,
        message: Some(err.message),
        data: json!({"error_code": err.code}),
    })
}

fn same_deployment(previous: &CloudflareConfig, next: &CloudflareConfig) -> bool {
    previous.worker_url == next.worker_url
        && previous.api_token == next.api_token
        && previous.channel == next.channel
        && previous.account_id == next.account_id
}

async fn still_selected<H: Host>(host: &H, config: &CloudflareConfig) -> bool {
    load_config(host)
        .await
        .is_ok_and(|saved| same_deployment(&saved, config))
}

async fn deploy_and_persist<H: Host>(
    host: &H,
    config: CloudflareConfig,
    interactive: bool,
) -> Result<provision::Deployment, HostError> {
    let deployment = provision::update_existing(host, config, interactive).await?;
    if !still_selected(host, &deployment.config).await {
        return Err(HostError::new(
            "cloudflare_config",
            "The selected Worker changed.",
        ));
    }
    if deployment.changed {
        mark_succeeded(host).await;
    } else {
        clear_update_state(host).await;
        emit_sidebar_slots_updated(host).await;
    }
    persist_ready(host, &deployment.config).await?;
    Ok(deployment)
}

async fn refresh_registered_inventory<H: Host>(host: &H, expected: Option<&CloudflareConfig>) {
    let Ok(saved) = load_config(host).await else {
        return;
    };
    if expected.is_some_and(|config| !same_deployment(config, &saved)) {
        return;
    }
    let inv = api::cached_inventory(host, &saved).await;
    let _ = store::put(host, NAMESPACE, INVENTORY_KEY, &inv).await;
    let _ = register_ready_inventory(host, &saved, inv).await;
    let _ = emit_updated(host).await;
}

async fn persist_ready<H: Host>(host: &H, config: &CloudflareConfig) -> Result<(), HostError> {
    if !still_selected(host, config).await {
        return Err(HostError::new(
            "cloudflare_config",
            "The selected Worker changed.",
        ));
    }
    store::put(host, NAMESPACE, CONFIG_KEY, config).await?;
    crate::profile_sync::schedule_pull(host, config).await;
    let inv = api::cached_inventory(host, config).await;
    let _ = store::put(host, NAMESPACE, INVENTORY_KEY, &inv).await;
    register_ready_inventory(host, config, inv).await?;
    emit_updated(host).await
}

async fn restore_after_failed_update<H: Host>(host: &H, config: &CloudflareConfig, error: &str) {
    let Ok(saved) = load_config(host).await else {
        return;
    };
    if !same_deployment(config, &saved) {
        return;
    }
    let mut config = saved;
    if config.available.take().is_some() {
        let _ = store::put(host, NAMESPACE, CONFIG_KEY, &config).await;
    }
    mark_failed(host, error).await;
    let mut inv = api::cached_inventory(host, &config).await;
    let _ = store::put(host, NAMESPACE, INVENTORY_KEY, &inv).await;
    inv.note = Some(format!("Worker update failed: {error}"));
    let _ = api::register_target_full(
        host,
        RuntimeReadiness::Ready,
        Some(format!("Connected ({}) · Update failed", config.account)),
        None,
        Some(inv),
    )
    .await;
    let _ = emit_updated(host).await;
}

fn truncate_error(raw: &str) -> String {
    let first = raw
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("Update failed");
    if first.chars().count() <= MAX_SIDEBAR_ERROR_CHARS {
        return first.to_owned();
    }
    let prefix: String = first
        .chars()
        .take(MAX_SIDEBAR_ERROR_CHARS.saturating_sub(1))
        .collect();
    format!("{prefix}…")
}
