use nacho_contracts::managed_updates::{ManagedUpdate, ManagedUpdateReq, UpdateStatus};
use serde_json::{Value, json};

use crate::api::{CloudflareConfig, load_config};
use crate::host::{Host, HostError, decode, encode};
use crate::sidebar_ui::{WorkerUpdatePhase, WorkerUpdateState};
use crate::update;

fn validate(input: Value) -> Result<(), HostError> {
    let req: ManagedUpdateReq = decode(input)?;
    if req.id != "worker" {
        return Err(HostError::new("unknown_item", "Unknown Worker update"));
    }
    Ok(())
}

pub(crate) async fn dispatch<H: Host>(
    host: &H,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if method == "list" {
        if input["sidebar_only"] == true {
            return Ok(json!([]));
        }
        let Ok(cfg) = load_config(host).await else {
            return Ok(json!([]));
        };
        return encode(&[item(&cfg, update::load_update_state(host).await)]);
    }
    validate(input)?;
    match method {
        "check" => encode(&update::check_worker(host).await?),
        "apply" => encode(&update::run_update_worker(host, false).await?),
        "dismiss" => encode(&update::dismiss_worker_update(host).await?),
        _ => Err(HostError::new("unknown_method", "Unknown Worker action")),
    }
}

fn item(cfg: &CloudflareConfig, state: WorkerUpdateState) -> ManagedUpdate {
    let current = cfg.observed.as_ref().and_then(|obs| obs.release.as_ref());
    let verified = cfg
        .observed
        .as_ref()
        .is_some_and(|obs| obs.manifest_digest.is_some());
    let status = match state.phase {
        WorkerUpdatePhase::Updating => UpdateStatus::Updating,
        WorkerUpdatePhase::Failed => UpdateStatus::Failed,
        _ if cfg.available.is_some() || cfg.outdated() => UpdateStatus::Available,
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
        id: "worker".into(),
        label: "Cloudflare Worker".into(),
        category: "Runtime".into(),
        target: cfg.channel.clone(),
        current_version: (cfg.worker_api != 0).then(|| format!("API {}", cfg.worker_api)),
        current_build_id: current.map(|r| r.build_id.clone()),
        latest_version: latest.map(|r| format!("API {}", r.worker_api)),
        latest_build_id: latest.map(|r| r.build_id.clone()),
        status,
        auto_update: !cfg.worker_url.trim().is_empty()
            && cfg
                .api_token
                .as_deref()
                .is_some_and(|t| !t.trim().is_empty()),
        can_apply: matches!(status, UpdateStatus::Available | UpdateStatus::Failed),
        message: state.message,
    }
}
