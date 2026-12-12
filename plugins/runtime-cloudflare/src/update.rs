use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::runtime::RuntimeReadiness;
use nacho_contracts::services;
use nacho_contracts::storage::KvDeleteReq;
use nacho_contracts::timer::ScheduleTimerReq;
use nacho_contracts::ui::UiActionRes;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::{
    self, CloudflareConfig, auth_headers, emit_sidebar_slots_updated, emit_updated, load_config,
    register_ready_inventory, set_loop_phase, set_setup_phase,
};
use crate::host::{Host, HostError, call_json, call_void};
use crate::inventory;
use crate::manifest::{
    CLEAR_UPDATE_NOTICE_TOPIC, CONFIG_KEY, ID, INVENTORY_KEY, NAMESPACE, UPDATE_UI_KEY,
};
use crate::provision::{self, REQUIRED_WORKER_API};
use crate::sidebar_ui::{WorkerUpdatePhase, WorkerUpdateState};
use crate::store;

const CLEAR_NOTICE_DELAY_MS: u64 = 6_000;
const MAX_SIDEBAR_ERROR_CHARS: usize = 96;

#[derive(Debug, Deserialize)]
struct HealthRes {
    #[serde(default)]
    worker_api: u32,
}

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
    let del = KvDeleteReq {
        namespace: NAMESPACE.to_owned(),
        key: UPDATE_UI_KEY.to_owned(),
    };
    let _ = call_void(host, services::STORAGE, "kv_delete", &del).await;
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
        && config.worker_api < REQUIRED_WORKER_API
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

pub(crate) async fn probe_worker_api<H: Host>(
    host: &H,
    config: &CloudflareConfig,
) -> Option<u32> {
    let base = config.worker_url.trim_end_matches('/');
    let req = HttpRequest {
        method: "GET".to_owned(),
        url: format!("{base}/health"),
        headers: auth_headers(config),
        body: None,
        timeout_ms: Some(10_000),
    };
    let resp: HttpResponse = call_json(host, services::HTTP, "request", &req).await.ok()?;
    if resp.status == 404 {
        return Some(0);
    }
    if resp.status >= 400 {
        return None;
    }
    let parsed: HealthRes = serde_json::from_str(&resp.body).ok()?;
    Some(parsed.worker_api)
}

pub(crate) async fn run_update_worker<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let Ok(config) = load_config(host).await else {
        return Ok(UiActionRes {
            ok: false,
            message: Some("Connect Cloudflare first to update the worker.".to_owned()),
            data: Value::Null,
        });
    };
    mark_updating(host).await;
    set_setup_phase(host, "Updating Cloudflare Worker...").await?;
    match deploy_and_persist(host, config.clone()).await {
        Ok(updated) => Ok(UiActionRes {
            ok: true,
            message: Some("Cloudflare Worker updated".to_owned()),
            data: json!({
                "worker_url": updated.worker_url,
                "worker_api": updated.worker_api,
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

pub(crate) async fn ensure_worker_current<H: Host>(
    host: &H,
    mut config: CloudflareConfig,
    session_id: Option<&str>,
) -> CloudflareConfig {
    if config.worker_api >= REQUIRED_WORKER_API {
        return config;
    }
    let Some(remote_api) = probe_worker_api(host, &config).await else {
        return config;
    };
    if remote_api >= REQUIRED_WORKER_API {
        config.worker_api = remote_api;
        clear_update_state(host).await;
        let _ = persist_ready(host, &config, None).await;
        emit_sidebar_slots_updated(host).await;
        return config;
    }
    if let Some(sid) = session_id {
        set_loop_phase(host, sid, "Updating Cloud worker...").await;
    }
    mark_updating(host).await;
    let _ = set_setup_phase(host, "Updating Cloudflare Worker...").await;
    match deploy_and_persist(host, config.clone()).await {
        Ok(updated) => updated,
        Err(err) => {
            restore_after_failed_update(host, &config, &err.message).await;
            config
        }
    }
}

async fn deploy_and_persist<H: Host>(
    host: &H,
    mut config: CloudflareConfig,
) -> Result<CloudflareConfig, HostError> {
    let worker_url = provision::redeploy(host, &config.worker_url).await?;
    config.worker_url = worker_url;
    config.worker_api = REQUIRED_WORKER_API;
    persist_ready(host, &config, None).await?;
    mark_succeeded(host).await;
    Ok(config)
}

async fn persist_ready<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    note_override: Option<String>,
) -> Result<(), HostError> {
    store::put(host, NAMESPACE, CONFIG_KEY, config).await?;
    let mut inv = inventory::baseline_inventory(config);
    if let Some(note) = note_override {
        inv.note = Some(note);
    }
    let _ = store::put(host, NAMESPACE, INVENTORY_KEY, &inv).await;
    register_ready_inventory(host, config, inv).await?;
    emit_updated(host).await
}

async fn restore_after_failed_update<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    error: &str,
) {
    let mut inv = inventory::baseline_inventory(config);
    inv.note = Some(format!("Automatic worker update failed: {error}"));
    let _ = store::put(host, NAMESPACE, INVENTORY_KEY, &inv).await;
    let _ = api::register_target_full(
        host,
        RuntimeReadiness::Ready,
        Some(format!("Connected ({}) · Update available", config.account)),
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
