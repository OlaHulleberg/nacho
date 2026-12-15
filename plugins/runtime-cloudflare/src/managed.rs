use nacho_contracts::managed_updates::{
    ManagedUpdate, ManagedUpdateOutcome as Outcome, ManagedUpdateReq, ManagedUpdateRes,
    UpdateStatus,
};
use nacho_contracts::ui::UiActionRes;
use serde_json::{Value, json};

use crate::api::{CloudflareConfig, ENROLLMENT_REQUIRED, stored_config};
use crate::host::{Host, HostError, decode, encode};
use crate::sidebar_ui::{WorkerUpdatePhase, WorkerUpdateState};
use crate::update;

pub(crate) async fn dispatch<H: Host>(
    host: &H,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if method == "list" {
        if input["sidebar_only"] == true {
            return Ok(json!([]));
        }
        let Ok(Some(cfg)) = stored_config(host).await else {
            return Ok(json!([]));
        };
        return encode(&[item(&cfg, update::load_update_state(host).await)]);
    }
    let req: ManagedUpdateReq = decode(input)?;
    let matches_worker = req.id == "worker"
        || (method == "check"
            && req.id == "*"
            && (req.ids.is_empty() || req.ids.iter().any(|id| id == "worker")));
    if !matches_worker {
        return Err(HostError::new("unknown_item", "Unknown Worker update"));
    }
    if req.background
        && matches!(method, "check" | "apply")
        && update::load_update_state(host).await.phase == WorkerUpdatePhase::Updating
    {
        return encode(&ManagedUpdateRes {
            ok: true,
            outcome: Outcome::DeferredBusy,
            message: Some("Worker update already in progress.".into()),
            items: Vec::new(),
        });
    }
    if method == "apply" && crate::rollout::locally_busy(host).await {
        return encode(&ManagedUpdateRes {
            ok: true,
            outcome: Outcome::DeferredBusy,
            message: Some("Worker update deferred until idle.".into()),
            items: Vec::new(),
        });
    }
    let result = match method {
        "check" => update::check_worker(host).await,
        "apply" => update::run_update_worker(host, false).await,
        "dismiss" => update::dismiss_worker_update(host).await,
        _ => return Err(HostError::new("unknown_method", "Unknown Worker action")),
    };
    response(method, result)
}

#[derive(serde::Serialize)]
struct WorkerResponse {
    #[serde(flatten)]
    result: ManagedUpdateRes,
    data: Value,
}

fn response(method: &str, result: Result<UiActionRes, HostError>) -> Result<Value, HostError> {
    let action = match result {
        Ok(action) => action,
        Err(error) => {
            return encode(&ManagedUpdateRes {
                ok: false,
                outcome: Outcome::Failed,
                message: Some(error.message),
                items: Vec::new(),
            });
        }
    };
    let outcome = match method {
        _ if !action.ok => Outcome::Failed,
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

fn item(cfg: &CloudflareConfig, state: WorkerUpdateState) -> ManagedUpdate {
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
        WorkerUpdatePhase::Succeeded => UpdateStatus::Current,
        _ if verified => UpdateStatus::Current,
        _ => UpdateStatus::Unchecked,
    };
    let latest = if status == UpdateStatus::Current {
        current
    } else {
        cfg.available.as_ref()
    };
    ManagedUpdate {
        current_version: (cfg.worker_api != 0).then(|| format!("API {}", cfg.worker_api)),
        current_build_id: current.map(|r| r.build_id.clone()),
        latest_version: latest.map(|r| format!("API {}", r.worker_api)),
        latest_build_id: latest.map(|r| r.build_id.clone()),
        status,
        auto_update: !cfg.worker_url.trim().is_empty(),
        can_apply: matches!(status, UpdateStatus::Available | UpdateStatus::Failed),
        message: state.message,
        ..worker
    }
}
