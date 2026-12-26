use nacho_contracts::managed_updates::{
    ManagedUpdate, ManagedUpdateOutcome as Outcome, ManagedUpdateReq, ManagedUpdateRes,
    UpdateStatus,
};
use nacho_contracts::ui::UiActionRes;
use serde_json::{Value, json};

use crate::api::{CloudflareConfig, ENROLLMENT_REQUIRED, stored_config};
use crate::host::{Host, HostError, decode, encode};
use crate::rollout::DeployLeaseState;
use crate::sidebar_ui::{WorkerUpdatePhase, WorkerUpdateState};
use crate::update;

pub(crate) async fn dispatch<H: Host>(
    host: &H,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if matches!(method, "force_pause_update" | "cancel_update") {
        return crate::pool::operation(
            host,
            json!({"service":"service.update_provider.acp_proxy","method":method,"input":input}),
        )
        .await;
    }
    if method == "list" {
        if input["sidebar_only"] == true {
            return Ok(json!([]));
        }
        let Ok(Some(cfg)) = stored_config(host).await else {
            return Ok(json!([]));
        };
        let lease = if input["cached_only"] != true
            && cfg
                .observed
                .as_ref()
                .is_some_and(|o| crate::rollout::pause_active(true, &o.capabilities))
        {
            crate::rollout::fetch_deploy_lease(host, &cfg).await.ok()
        } else {
            crate::rollout::cached_deploy_lease(host).await
        };
        return encode(&[item(
            &cfg,
            update::load_update_state(host).await,
            lease.as_ref(),
        )]);
    }
    let req: ManagedUpdateReq = decode(input)?;
    let matches_worker = req.id == "worker"
        || (method == "check"
            && req.id == "*"
            && (req.ids.is_empty() || req.ids.iter().any(|id| id == "worker")));
    if !matches_worker {
        return Err(HostError::new("unknown_item", "Unknown Worker update"));
    }
    if method == "apply" && defer_busy(host, req.background).await {
        return encode(&ManagedUpdateRes {
            ok: true,
            outcome: Outcome::DeferredBusy,
            message: Some("Worker update deferred until idle.".into()),
            items: Vec::new(),
        });
    }
    let result = match method {
        "check" => update::check_worker(host).await,
        "apply" => update::run_update_worker(host, !req.background).await,
        "dismiss" => update::dismiss_worker_update(host).await,
        _ => return Err(HostError::new("unknown_method", "Unknown Worker action")),
    };
    response(method, result, req.background)
}

async fn defer_busy<H: Host>(host: &H, background: bool) -> bool {
    if !crate::rollout::locally_busy(host).await {
        return false;
    }
    background
        || !stored_config(host)
            .await
            .ok()
            .flatten()
            .and_then(|cfg| cfg.observed)
            .is_some_and(|o| crate::rollout::pause_active(true, &o.capabilities))
}

fn skipped_missing_device() -> Result<Value, HostError> {
    encode(&ManagedUpdateRes {
        ok: true,
        outcome: Outcome::Skipped,
        message: Some(update::MISSING_CLI_MESSAGE.into()),
        items: Vec::new(),
    })
}

#[derive(serde::Serialize)]
struct WorkerResponse {
    #[serde(flatten)]
    result: ManagedUpdateRes,
    data: Value,
}

fn response(
    method: &str,
    result: Result<UiActionRes, HostError>,
    background: bool,
) -> Result<Value, HostError> {
    let action = match result {
        Ok(action) => action,
        Err(error) if background && update::lacks_local_deploy_cli(&error.code) => {
            return skipped_missing_device();
        }
        Err(error) => {
            return encode(&ManagedUpdateRes {
                ok: false,
                outcome: Outcome::Failed,
                message: Some(error.message),
                items: Vec::new(),
            });
        }
    };
    let missing_device = action.data["error_code"]
        .as_str()
        .is_some_and(update::lacks_local_deploy_cli);
    if background && !action.ok && missing_device {
        return skipped_missing_device();
    }
    let outcome = match method {
        _ if !action.ok => Outcome::Failed,
        _ if action.data["deferred_cli"] == true || action.data["cancelled"] == true => {
            Outcome::Skipped
        }
        _ if action.data["deferred_busy"] == true => Outcome::DeferredBusy,
        "check" if action.data["available"].is_null() => Outcome::UpToDate,
        "apply" if action.data["changed"] == false => Outcome::UpToDate,
        "dismiss" => Outcome::Skipped,
        _ => Outcome::Applied,
    };
    encode(&WorkerResponse {
        result: ManagedUpdateRes {
            ok: action.ok,
            outcome,
            message: action.message,
            items: Vec::new(),
        },
        data: action.data,
    })
}

fn item(
    cfg: &CloudflareConfig,
    state: WorkerUpdateState,
    lease: Option<&DeployLeaseState>,
) -> ManagedUpdate {
    let worker = ManagedUpdate {
        id: "worker".into(),
        label: "Cloudflare Worker".into(),
        category: "Runtime".into(),
        target: cfg.channel.clone(),
        ..Default::default()
    };
    if !cfg.enrolled() {
        return ManagedUpdate {
            status: UpdateStatus::Unavailable,
            message: Some(ENROLLMENT_REQUIRED.into()),
            ..worker
        };
    }
    let current = cfg.observed.as_ref().and_then(|obs| obs.release.as_ref());
    let verified = cfg
        .observed
        .as_ref()
        .is_some_and(|obs| obs.manifest_digest.is_some());
    let status = match state.phase {
        WorkerUpdatePhase::Updating => UpdateStatus::Updating,
        WorkerUpdatePhase::Failed => UpdateStatus::Failed,
        _ if cfg.available.is_some() => UpdateStatus::Available,
        _ if verified => UpdateStatus::Current,
        _ => UpdateStatus::Unchecked,
    };
    let latest = if status == UpdateStatus::Current {
        current
    } else {
        cfg.available.as_ref()
    };
    let mut update = ManagedUpdate {
        current_version: (cfg.worker_api != 0).then(|| format!("API {}", cfg.worker_api)),
        current_build_id: current.map(|r| r.build_id.clone()),
        latest_version: latest.map(|r| format!("API {}", r.worker_api)),
        latest_build_id: latest.map(|r| r.build_id.clone()),
        status,
        auto_update: !cfg.worker_url.trim().is_empty(),
        can_apply: matches!(status, UpdateStatus::Available | UpdateStatus::Failed),
        message: state.message,
        ..worker
    };
    apply_lease_overlay(&mut update, verified, current, lease);
    update
}

fn apply_lease_overlay(
    update: &mut ManagedUpdate,
    verified: bool,
    current: Option<&crate::release::Release>,
    lease: Option<&DeployLeaseState>,
) {
    let Some(state) = lease else {
        return;
    };
    update.conflicting_turns = state.conflicting_turns;
    if let Some(phase) = &state.active_pause_phase {
        update.active_pause_phase = Some(phase.clone());
        update.can_cancel = Some(phase == "pausing");
        update.can_force_pause = update.can_cancel;
        update.status = UpdateStatus::Updating;
        update.message = state.progress.clone();
        update.can_apply = false;
        return;
    }
    let reached_target = verified
        && current
            .zip(state.active.as_ref())
            .is_some_and(|(build, active)| {
                build.build_id == active.target_build_id && build.sequence == active.target_sequence
            });
    if reached_target {
        return;
    }
    let now = crate::release::now_ms();
    if let Some(message) = crate::rollout::active_lease_message(state, now) {
        update.status = UpdateStatus::Updating;
        update.can_apply = false;
        update.message = Some(message);
    } else if update.status == UpdateStatus::Available
        && let Some(message) = crate::rollout::pending_lease_message(state, now)
    {
        update.message = Some(message);
    }
}
