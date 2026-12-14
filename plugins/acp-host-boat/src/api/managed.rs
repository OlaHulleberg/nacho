use nacho_contracts::acp_remote::EnsureAcpEndpointReq;
use nacho_contracts::managed_updates::{
    ManagedUpdate, ManagedUpdateOutcome as Outcome, ManagedUpdateReq, ManagedUpdateRes,
    UpdateStatus,
};
use nacho_contracts::topics;
use serde_json::{Value, json};

use super::{
    BoatAcpConfig, BoatAcpVmState, ensure_endpoint, load_effective_config, operation_pool,
    probe_url, probe_url_with_timeout,
};
use crate::host::{Host, HostError, decode, encode};
use crate::lease::{self, EnsureLeaseReq, LeasePolicy, LeaseRunCtx, SandboxRecord};
use crate::manifest::{NAMESPACE, UPDATE_SERVICE};
use crate::{provision, release, store};

const CHECK_PROBE_TIMEOUT_MS: u64 = 1_200;

pub(super) async fn dispatch<H: Host>(
    host: &H,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    let pool = operation_pool(host).await?;
    if let Some(pool) = pool {
        return dispatch_cloud(host, pool, method, input).await;
    }
    let result = local(host, method, input).await;
    if method != "list" {
        let _ = host.emit(topics::UPDATES_CHANGED, Value::Null).await;
    }
    result
}

async fn dispatch_cloud<H: Host>(
    host: &H,
    pool: nacho_boat_client::cloud::Pool,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    let cache_key = format!("cloud_managed_list:{}", pool.id());
    if method == "list" {
        if input["sidebar_only"] == true {
            return Ok(json!([]));
        }
        if input["cached_only"] == true {
            return Ok(store::get::<Value, _>(host, NAMESPACE, &cache_key)
                .await
                .ok()
                .flatten()
                .unwrap_or_else(|| json!([])));
        }
        let result = pool.call(host, UPDATE_SERVICE, method, input).await?;
        let _ = store::put(host, NAMESPACE, &cache_key, &result).await;
        return Ok(result);
    }
    let _ = store::delete(host, NAMESPACE, &cache_key).await;
    let result = pool.call(host, UPDATE_SERVICE, method, input).await;
    let _ = host.emit(topics::UPDATES_CHANGED, Value::Null).await;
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
    let matches_proxy = req.id == "proxy"
        || (method == "check"
            && req.id == "*"
            && (req.ids.is_empty() || req.ids.iter().any(|id| id == "proxy")));
    if !matches_proxy || !matches!(method, "check" | "apply") {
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
    let active = if req.background {
        let Some((_, record)) = super::active_proxy(host, &cfg, &state).await else {
            return response(Outcome::Skipped, "No active proxy to update.");
        };
        Some(record)
    } else {
        None
    };
    if method == "check" && active.is_none() {
        return check_foreground(host, &cfg, state).await;
    }
    let Some(next) = release::latest(host, method == "check").await else {
        return Err(release_unavailable());
    };
    if method == "apply" && state.identity.as_ref().is_some_and(|id| !next.advances(id)) {
        return response(Outcome::UpToDate, "Proxy is up to date.");
    }
    let result = match active {
        Some(record) if method == "apply" => apply_active(host, &cfg, state, record, &next).await,
        Some(_) => Ok(state.identity),
        None => apply_foreground(host, &cfg).await,
    };
    update_result(method, &next, result)
}

fn release_unavailable() -> HostError {
    HostError::new(
        "proxy_release",
        "Proxy release unavailable. The installed proxy was left unchanged.",
    )
}

async fn check_foreground<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    state: BoatAcpVmState,
) -> Result<Value, HostError> {
    let now = lease::now_epoch_ms();
    let awake_url = state
        .archive_after_ms
        .filter(|&exp| exp > now)
        .and(state.endpoint_url.as_deref())
        .map(str::trim)
        .filter(|url| !url.is_empty());
    let (next_opt, probed) = match awake_url {
        Some(url) => {
            lease::join_both(
                release::latest(host, true),
                probe_url_with_timeout(host, cfg, url, CHECK_PROBE_TIMEOUT_MS),
            )
            .await
        }
        None => (release::latest(host, true).await, None),
    };
    let Some(next) = next_opt else {
        return Err(release_unavailable());
    };
    let identity_result = if let Some(live) = probed
        && state.identity.as_ref() != Some(&live)
    {
        Err(HostError::new(
            "boat_acp_route",
            "Proxy identity changed. Reconnect before updating.",
        ))
    } else {
        Ok(state.identity)
    };
    update_result("check", &next, identity_result)
}

fn update_result(
    method: &str,
    next: &release::Release,
    result: Result<Option<provision::Identity>, HostError>,
) -> Result<Value, HostError> {
    let current = match result {
        Err(error) if error.code == "boat_acp_busy" => {
            return response(Outcome::DeferredBusy, &error.message);
        }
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

async fn apply_active<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    mut state: BoatAcpVmState,
    record: SandboxRecord,
    next: &release::Release,
) -> Result<Option<provision::Identity>, HostError> {
    let sandbox_id = &state.sandbox_id;
    let policy = LeasePolicy::from_config(cfg);
    let idle_secs = lease::DEFAULT_IDLE_TTL_SECS;
    let op_ttl_secs = policy.active_ttl_secs(idle_secs);
    let mut grant = lease::ensure_active_lease(
        host,
        cfg,
        &EnsureLeaseReq {
            sandbox_id,
            record: &record,
            op_ttl_secs,
            force_extend: false,
        },
    )
    .await?;
    let opts = provision::EnsureProxyOpts {
        defer_if_busy: true,
        sandbox_id,
        release: Some(next),
        idle_secs: super::proxy_idle_secs(idle_secs, op_ttl_secs),
        session_id: None,
    };
    let mut ctx = LeaseRunCtx {
        sandbox_id,
        lease: &mut grant,
        policy: &policy,
        op_ttl_secs,
    };
    let identity = lease::run_with_lease_renewal(
        host,
        cfg,
        &mut ctx,
        provision::ensure_proxy_ready(host, cfg, &opts),
    )
    .await?;
    let url = state.endpoint_url.as_deref().unwrap_or_default();
    if probe_url(host, cfg, url).await.as_ref() != Some(&identity) {
        return Err(HostError::new(
            "boat_acp_route",
            "Could not verify the updated proxy.",
        ));
    }
    state.identity = Some(identity);
    state.verified_at_ms = lease::now_epoch_ms();
    state.archive_after_ms = Some(grant.effective_deadline_ms);
    store::put(host, NAMESPACE, cfg.state_key(), &state).await?;
    Ok(state.identity)
}

fn response(outcome: Outcome, message: &str) -> Result<Value, HostError> {
    encode(&ManagedUpdateRes {
        ok: outcome != Outcome::Failed,
        outcome,
        message: Some(message.into()),
        items: Vec::new(),
    })
}

async fn apply_foreground<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
) -> Result<Option<provision::Identity>, HostError> {
    let req = EnsureAcpEndpointReq {
        session_id: String::new(),
        force_refresh: true,
        idle_timeout_secs: 0,
    };
    ensure_endpoint(host, req, true).await?;
    Ok(
        store::get::<BoatAcpVmState, _>(host, NAMESPACE, cfg.state_key())
            .await?
            .and_then(|vm| vm.identity),
    )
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
