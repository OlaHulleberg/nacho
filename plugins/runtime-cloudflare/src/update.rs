use nacho_contracts::runtime::RuntimeReadiness;
use nacho_contracts::services;
use nacho_contracts::timer::ScheduleTimerReq;
use nacho_contracts::ui::UiActionRes;
use serde_json::{Value, json};

use crate::api::{
    self, CloudflareConfig, emit_sidebar_slots_updated, emit_updated, load_config,
    register_ready_inventory, set_loop_phase, set_setup_phase,
};
use crate::host::{Host, HostError, call_void};
use crate::manifest::{
    CLEAR_UPDATE_NOTICE_TOPIC, CONFIG_KEY, ID, INVENTORY_KEY, NAMESPACE, UPDATE_UI_KEY,
};
use crate::provision::{self, REQUIRED_WORKER_API};
use crate::release;
use crate::sidebar_ui::{WorkerUpdatePhase, WorkerUpdateState};
use crate::store;

const CLEAR_NOTICE_DELAY_MS: u64 = 6_000;
const MAX_SIDEBAR_ERROR_CHARS: usize = 96;

pub(crate) async fn load_update_state<H: Host>(host: &H) -> WorkerUpdateState {
    store::get(host, NAMESPACE, UPDATE_UI_KEY)
        .await
        .ok()
        .flatten()
        .unwrap_or_default()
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

pub(crate) async fn reset_stale_updating<H: Host>(host: &H) {
    let mut state = load_update_state(host).await;
    if state.phase == WorkerUpdatePhase::Updating {
        state.phase = WorkerUpdatePhase::Idle;
        state.message = None;
        let _ = save_update_state(host, &state).await;
    }
}

pub(crate) async fn mark_updating<H: Host>(host: &H) {
    let state = WorkerUpdateState {
        phase: WorkerUpdatePhase::Updating,
        message: None,
        dismissed_required_api: None,
    };
    let _ = save_update_state(host, &state).await;
    emit_sidebar_slots_updated(host).await;
}

pub(crate) async fn mark_succeeded<H: Host>(host: &H) {
    let state = WorkerUpdateState {
        phase: WorkerUpdatePhase::Succeeded,
        message: None,
        dismissed_required_api: None,
    };
    let _ = save_update_state(host, &state).await;
    schedule_clear_notice(host).await;
    emit_sidebar_slots_updated(host).await;
}

pub(crate) async fn mark_failed<H: Host>(host: &H, error: &str) {
    let state = WorkerUpdateState {
        phase: WorkerUpdatePhase::Failed,
        message: Some(truncate_error(error)),
        dismissed_required_api: None,
    };
    let _ = save_update_state(host, &state).await;
    emit_sidebar_slots_updated(host).await;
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
    if state.phase == WorkerUpdatePhase::Succeeded {
        state.phase = WorkerUpdatePhase::Idle;
        state.message = None;
        save_update_state(host, &state).await?;
        emit_sidebar_slots_updated(host).await;
        let _ = emit_updated(host).await;
    }
    Ok(())
}

async fn schedule_clear_notice<H: Host>(host: &H) {
    let req = ScheduleTimerReq {
        timer_id: Some("nacho.runtime.cloudflare.clear-update-notice".to_owned()),
        delay_ms: CLEAR_NOTICE_DELAY_MS,
        topic: CLEAR_UPDATE_NOTICE_TOPIC.to_owned(),
        payload: json!({}),
        owner_plugin_id: ID.to_owned(),
    };
    let _ = call_void(host, services::TIMER, "schedule", &req).await;
}

async fn check_release<H: Host>(host: &H, config: &mut CloudflareConfig) -> Result<(), HostError> {
    crate::rollout::Record::observe(host, config).await?;
    let account = crate::identity::resolve(host, Some(config), false).await?;
    config.account_id = Some(account.id.clone());
    let bundle = crate::deploy::verified_release(host, &account.id).await?;
    config.available = crate::rollout::Record::negotiate(host, config, &account.id, bundle.target)
        .await?
        .map(|record| record.target.release);
    Ok(())
}

pub(crate) async fn check_worker<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let mut config = load_config(host).await?;
    config.available = None;
    let result = check_release(host, &mut config).await;
    persist_ready(host, &config).await?;
    clear_update_state(host).await;
    emit_sidebar_slots_updated(host).await;
    let message = match &result {
        Err(error) => error.message.clone(),
        Ok(()) if config.available.is_some() => {
            "A compatible Worker update is available.".to_owned()
        }
        Ok(()) => "Cloudflare Worker already current.".to_owned(),
    };
    Ok(UiActionRes {
        ok: result.is_ok(),
        message: Some(message),
        data: json!({ "available": config.available }),
    })
}

pub(crate) async fn run_update_worker<H: Host>(
    host: &H,
    interactive: bool,
) -> Result<UiActionRes, HostError> {
    let Ok(config) = load_config(host).await else {
        return Ok(UiActionRes {
            ok: false,
            message: Some("Connect Cloudflare first to update the worker.".to_owned()),
            data: Value::Null,
        });
    };
    mark_updating(host).await;
    set_setup_phase(host, "Updating Cloudflare Worker...").await?;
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
        Err(err) => {
            restore_after_failed_update(host, &config, &err.message).await;
            Ok(UiActionRes {
                ok: false,
                message: Some(err.message),
                data: Value::Null,
            })
        }
    }
}

fn same_deployment(previous: &CloudflareConfig, next: &CloudflareConfig) -> bool {
    previous.worker_url == next.worker_url
        && previous.api_token == next.api_token
        && previous.channel == next.channel
        && previous.account_id.as_ref().is_none_or(|id| Some(id) == next.account_id.as_ref())
}

async fn still_selected<H: Host>(host: &H, config: &CloudflareConfig) -> bool {
    load_config(host).await.is_ok_and(|saved| same_deployment(&saved, config))
}

pub(crate) async fn ensure_worker_current<H: Host>(
    host: &H,
    mut config: CloudflareConfig,
    session_id: Option<&str>,
) -> CloudflareConfig {
    if session_id.is_some()
        && config
            .observed
            .as_ref()
            .is_some_and(|obs| (0..300_000).contains(&(release::now_ms() - obs.observed_at_ms)))
    {
        return config;
    }
    let outdated = config.outdated();
    if crate::rollout::Record::observe(host, &mut config)
        .await
        .is_err()
    {
        return config;
    }
    if !still_selected(host, &config).await {
        return config;
    }
    if !config.outdated() {
        if outdated {
            clear_update_state(host).await;
        }
        let _ = persist_ready(host, &config).await;
        emit_sidebar_slots_updated(host).await;
        return config;
    }
    auto_update(host, config, session_id).await
}

async fn auto_update<H: Host>(
    host: &H,
    config: CloudflareConfig,
    session_id: Option<&str>,
) -> CloudflareConfig {
    let _ = store::put(host, NAMESPACE, CONFIG_KEY, &config).await;
    if let Some(sid) = session_id {
        set_loop_phase(host, sid, "Updating Cloud worker...").await;
    }
    mark_updating(host).await;
    let _ = set_setup_phase(host, "Updating Cloudflare Worker...").await;
    match deploy_and_persist(host, config.clone(), false).await {
        Ok(updated) => updated.config,
        Err(err) => {
            restore_after_failed_update(host, &config, &err.message).await;
            config
        }
    }
}

async fn deploy_and_persist<H: Host>(
    host: &H,
    config: CloudflareConfig,
    interactive: bool,
) -> Result<provision::Deployment, HostError> {
    let deployment = provision::deploy_worker(host, Some(config), interactive).await?;
    persist_ready(host, &deployment.config).await?;
    if deployment.changed {
        mark_succeeded(host).await;
    } else {
        clear_update_state(host).await;
        emit_sidebar_slots_updated(host).await;
    }
    Ok(deployment)
}

async fn persist_ready<H: Host>(host: &H, config: &CloudflareConfig) -> Result<(), HostError> {
    if !still_selected(host, config).await {
        return Err(HostError::new(
            "cloudflare_config",
            "The selected Worker changed.",
        ));
    }
    store::put(host, NAMESPACE, CONFIG_KEY, config).await?;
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
    mark_failed(host, error).await;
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
