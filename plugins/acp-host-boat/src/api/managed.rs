use nacho_contracts::acp_remote::EnsureAcpEndpointReq;
use nacho_contracts::managed_updates::{
    ManagedUpdate, ManagedUpdateOutcome as Outcome, ManagedUpdateReq, ManagedUpdateRes,
    UpdateStatus,
};
use nacho_contracts::{services, topics};
use serde_json::{Value, json};

use super::{
    BoatAcpConfig, BoatAcpVmState, cloud_selected, ensure_endpoint, load_effective_config,
    probe_url,
};
use crate::host::{Host, HostError, decode, encode};
use crate::manifest::{NAMESPACE, UPDATE_SERVICE};
use crate::{provision, release, store};

pub(super) async fn dispatch<H: Host>(
    host: &H,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    let cloud = cloud_selected(host).await?;
    if method == "list" && input["sidebar_only"] == true && cloud {
        return Ok(json!([]));
    }
    let result = if cloud {
        let request = json!({"service": UPDATE_SERVICE, "method":method, "input":input});
        host.call(services::RUNTIMES, "pool_operation", request)
            .await
    } else {
        local(host, method, input).await
    };
    if method != "list" {
        let _ = host.emit(topics::UPDATES_CHANGED, Value::Null).await;
    }
    result
}

async fn local<H: Host>(host: &H, method: &str, input: Value) -> Result<Value, HostError> {
    let cfg = load_effective_config(host).await?;
    let state = store::get::<BoatAcpVmState, _>(host, NAMESPACE, cfg.state_key())
        .await?
        .unwrap_or_default();
    if method == "list" {
        return encode(&[item(
            &cfg,
            state.identity.as_ref(),
            release::cached(host).await.release.as_ref(),
        )]);
    }
    let req: ManagedUpdateReq = decode(input)?;
    if req.id != "proxy" || !matches!(method, "check" | "apply") {
        return Err(super::unknown(UPDATE_SERVICE, method));
    }
    if !provision::managed(&cfg) || cfg.api_key.trim().is_empty() {
        return Err(HostError::new(
            "proxy_config",
            "Automatic proxy releases are disabled.",
        ));
    }
    if method == "apply" && state.identity.is_none() {
        return response(Outcome::Skipped, "No installed proxy to update.");
    }
    let Some(next) = release::latest(host, method == "check").await else {
        return Err(HostError::new(
            "proxy_release",
            "Proxy release unavailable. The installed proxy was left unchanged.",
        ));
    };
    if method == "apply" {
        if state.identity.as_ref().is_some_and(|id| !next.advances(id)) {
            return response(Outcome::UpToDate, "Proxy is up to date.");
        }
        if req.background && super::peek_cached_endpoint(host, &cfg).await.is_none() {
            return response(Outcome::Skipped, "No active proxy to update.");
        }
    }
    let current = match checked_identity(host, &cfg, state, method).await {
        Ok(current) => current,
        Err(error) => return response(Outcome::Failed, &error.message),
    };
    match current {
        None if method == "apply" => response(Outcome::Failed, "Could not verify proxy update."),
        None => response(
            Outcome::Skipped,
            "The proxy will be installed on first use.",
        ),
        Some(id) if !next.advances(&id) && method == "apply" => {
            response(Outcome::Applied, "Proxy updated.")
        }
        Some(id) if !next.advances(&id) => response(Outcome::UpToDate, "Proxy is up to date."),
        Some(_) if method == "check" => response(Outcome::Applied, "A proxy update is available."),
        Some(_) => response(
            Outcome::DeferredBusy,
            "Proxy update deferred. Retry when idle or check the release assets.",
        ),
    }
}

fn response(outcome: Outcome, message: &str) -> Result<Value, HostError> {
    encode(&ManagedUpdateRes {
        ok: outcome != Outcome::Failed,
        outcome,
        message: Some(message.into()),
    })
}

async fn checked_identity<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    state: BoatAcpVmState,
    method: &str,
) -> Result<Option<provision::Identity>, HostError> {
    if method == "check" {
        if let Some(url) = &state.endpoint_url
            && let Some(live) = probe_url(host, cfg, url).await
            && state.identity.as_ref() != Some(&live)
        {
            return Err(HostError::new(
                "boat_acp_route",
                "Proxy identity changed. Reconnect before updating.",
            ));
        }
        Ok(state.identity)
    } else {
        let req = EnsureAcpEndpointReq {
            session_id: String::new(),
            force_refresh: true,
            idle_timeout_secs: 0,
        };
        ensure_endpoint(host, req).await?;
        Ok(
            store::get::<BoatAcpVmState, _>(host, NAMESPACE, cfg.state_key())
                .await?
                .and_then(|vm| vm.identity),
        )
    }
}

fn item(
    cfg: &BoatAcpConfig,
    current: Option<&provision::Identity>,
    release: Option<&release::Release>,
) -> ManagedUpdate {
    let managed = provision::managed(cfg);
    let next = release.filter(|_| managed);
    let status = if cfg.api_key.trim().is_empty() {
        UpdateStatus::Unavailable
    } else if !managed {
        UpdateStatus::Pinned
    } else if let (Some(next), Some(current)) = (next, current) {
        if next.advances(current) {
            UpdateStatus::Available
        } else {
            UpdateStatus::Current
        }
    } else {
        UpdateStatus::Unchecked
    };
    ManagedUpdate {
        id: "proxy".into(),
        label: "ACP proxy".into(),
        category: "Daemon".into(),
        target: "Boat.dev".into(),
        current_version: current.map(|v| v.version.clone()),
        current_build_id: current.map(|v| v.build_id.clone()),
        latest_version: next.map(|v| v.version.clone()),
        latest_build_id: next.map(|v| v.build_id.clone()),
        auto_update: managed && current.is_some() && status != UpdateStatus::Unavailable,
        can_apply: status == UpdateStatus::Available,
        status,
        message: match status {
            UpdateStatus::Pinned => Some("Custom release settings".into()),
            UpdateStatus::Unavailable => Some("Connect a host to manage this proxy.".into()),
            _ if current.is_none() => Some("Installs on first use.".into()),
            _ => None,
        },
    }
}
