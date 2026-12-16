use nacho_boat_client::{
    Connection,
    cloud::{Pool, ProbeMode},
    http::{boat_json, is_stopping_conflict_error, resume_sandbox, stop_sandbox},
    lease::now_epoch_ms,
    ownership::{ResumeBoundReq, Scope},
};
use std::collections::BTreeMap;

use nacho_contracts::acp_remote::{
    AcpActionButton, AcpConfigField, AcpHostDescriptor, AcpHostEndpoint, AcpHostKind,
    AcpHostReadiness, EnsureAcpEndpointReq, RegisterAcpHostReq,
};
use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::services;
use nacho_contracts::topics;
use nacho_contracts::ui::{UiActionReq, UiActionRes};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void, decode, encode};
use crate::lease::{self, EnsureLeaseReq, LeaseGrant, LeasePolicy, LeaseRunCtx, SandboxRecord};
use crate::manifest::{
    CONFIG_KEY, DEFAULT_MACHINE_TYPE, DEFAULT_PROXY_PORT, HOST_ID, ID, NAMESPACE, SERVICE,
    STATE_KEY,
};
mod backups;
mod managed;
mod onboarding;
use crate::provision;
use crate::store;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct BoatAcpConfig {
    #[serde(skip)]
    pub separate_local: bool,
    #[serde(skip)]
    pub restored_generation: Option<u64>,
    #[serde(flatten)]
    pub connection: nacho_boat_client::Connection,
    #[serde(default = "default_machine")]
    pub machine_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_name: Option<String>,
    #[serde(default = "default_port")]
    pub proxy_port: u16,
    #[serde(default)]
    pub proxy_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_binary_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_binary_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_checksums_url: Option<String>,
}

impl Default for BoatAcpConfig {
    fn default() -> Self {
        Self {
            separate_local: false,
            restored_generation: None,
            connection: Default::default(),
            machine_type: default_machine(),
            snapshot_name: None,
            proxy_port: default_port(),
            proxy_token: String::new(),
            proxy_binary_url: None,
            proxy_binary_sha256: None,
            proxy_checksums_url: None,
        }
    }
}

fn default_machine() -> String {
    DEFAULT_MACHINE_TYPE.to_owned()
}

fn default_port() -> u16 {
    DEFAULT_PROXY_PORT
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct BoatAcpVmState {
    sandbox_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    restored_generation: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    endpoint_url: Option<String>,
    #[serde(default)]
    verified_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    archive_after_ms: Option<u64>,
    #[serde(default)]
    identity: Option<provision::Identity>,
}

pub(crate) const PROBE_REFRESH_TOPIC: &str = "acp_host_boat.cloud_probe_refresh";

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    let cfg = load_effective_config(host).await?;
    onboarding::register(host).await;
    register_host_with_mode(host, &cfg, None, ProbeMode::Boot).await
}

pub(crate) async fn handle_event(
    host: &impl Host,
    topic: &str,
    data: Value,
) -> Result<(), HostError> {
    if topic == PROBE_REFRESH_TOPIC
        || topic == nacho_boat_client::CONNECTION_CHANGED
        || nacho_boat_client::cloud::pool_changed(topic, &data)
    {
        let cfg = load_effective_config(host).await?;
        register_host_with_mode(host, &cfg, None, ProbeMode::Fresh).await?;
    } else if nacho_boat_client::cloud::runtime_changed(topic, &data) {
        let cfg = load_effective_config(host).await?;
        register_host_with_mode(host, &cfg, None, ProbeMode::Cached).await?;
    }
    Ok(())
}

#[cfg(feature = "native")]
pub(crate) async fn unmount<H: Host>(host: &H) -> Result<(), HostError> {
    let _ = host.call("service.ui.shell", "unregister_plugin", json!({"plugin_id":ID})).await;
    let req = nacho_contracts::acp_remote::UnregisterAcpHostReq {
        id: HOST_ID.to_owned(),
    };
    let _ = call_void(host, services::ACP_REMOTE, "unregister_host", &req).await;
    Ok(())
}

pub(crate) fn mutates_lifecycle(service: &str, method: &str) -> bool {
    matches!(
        (service, method),
        (crate::manifest::UPDATE_SERVICE, "apply")
            | (
                SERVICE,
                "ensure_endpoint"
                    | "sleep"
                    | "sleep_now"
                    | "reset_vm"
                    | "set_field"
                    | "ui_action"
                    | "save_saved_snapshot"
                    | "restore_saved_snapshot"
            )
    )
}

pub(crate) async fn dispatch<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if service == crate::manifest::UPDATE_SERVICE {
        return managed::dispatch(host, method, input).await;
    }
    if service == SERVICE && method == "ui_action" && input["action_id"] == "connect_worker" {
        return onboarding::connect(host, &input["payload"]).await;
    }
    if service == SERVICE && method == "peek_endpoint" {
        return if cloud_selected(host).await? {
            Ok(Value::Null)
        } else {
            peek_endpoint(host).await
        };
    }
    if let Some(pool) = operation_pool(host).await? {
        let result = pool.call(host, service, method, input).await;
        if method == "refresh" {
            refresh_registration(host).await?;
        } else if result.is_ok() && mutates_lifecycle(service, method) {
            emit_updated(host).await?;
        }
        return result;
    }
    dispatch_local(host, service, method, input).await
}

async fn dispatch_local<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if service != SERVICE {
        return Err(unknown(service, method));
    }
    match method {
        "ensure_endpoint" => ensure_endpoint(host, decode(input)?, false).await,
        "sleep" => sleep(host).await,
        "refresh" => refresh_registration(host).await,
        "persist_auth" => Ok(Value::Null),
        "save_saved_snapshot" => encode(&backups::save(host).await?),
        "restore_saved_snapshot" => encode(&backups::restore(host, &input).await?),
        "inventory" => {
            nacho_boat_client::lifecycle::scan(
                host,
                &require_config(host).await?.connection,
                Value::Null,
            )
            .await
        }
        "ui_action" => ui_action(host, decode(input)?).await,
        "set_field" => encode(&action_set_field(host, &input).await?),
        "sleep_now" => encode(&action_sleep_now(host).await?),
        "reset_vm" => encode(&action_reset_vm(host).await?),
        _ => Err(unknown(SERVICE, method)),
    }
}

async fn ui_action<H: Host>(host: &H, req: UiActionReq) -> Result<Value, HostError> {
    let res = match req.action_id.as_str() {
        "set_field" => action_set_field(host, &req.payload).await?,
        "sleep_now" => action_sleep_now(host).await?,
        "reset_vm" => action_reset_vm(host).await?,
        "save_saved_snapshot" => backups::save(host).await?,
        "restore_saved_snapshot" => backups::restore(host, &req.payload).await?,
        other => UiActionRes {
            ok: false,
            message: Some(format!("unsupported Boat ACP host action: {other}")),
            data: Value::Null,
        },
    };
    encode(&res)
}

async fn action_set_field<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let field = payload
        .get("field")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let field_id = format!("acp-field-{HOST_ID}-{field}");
    let val = extract_field(payload, &field_id, field).unwrap_or_default();
    let mut cfg = store::get::<BoatAcpConfig, _>(host, NAMESPACE, CONFIG_KEY)
        .await?
        .unwrap_or_default();
    match field {
        "snapshot_name" => {
            cfg.snapshot_name = (!val.is_empty()).then_some(val);
        }
        "proxy_token"
            if store::get::<bool, _>(host, "runtimes", "separate_local_acp")
                .await?
                .unwrap_or(false) =>
        {
            store::put(host, NAMESPACE, "local_proxy_token", &val).await?
        }
        "proxy_token" => cfg.proxy_token = val,
        "proxy_binary_url" => {
            cfg.proxy_binary_url = (!val.is_empty()).then_some(val);
        }
        "proxy_binary_sha256" => {
            cfg.proxy_binary_sha256 = (!val.is_empty()).then_some(val);
        }
        "proxy_checksums_url" => {
            cfg.proxy_checksums_url = (!val.is_empty()).then_some(val);
        }
        "api_key" => cfg.connection.api_key = val,
        other => {
            return Ok(UiActionRes {
                ok: false,
                message: Some(format!("Unknown field: {other}")),
                data: Value::Null,
            });
        }
    }
    store::put(host, NAMESPACE, CONFIG_KEY, &cfg).await?;
    let effective = load_effective_config(host).await?;
    register_host(host, &effective).await?;
    emit_updated(host).await?;
    Ok(UiActionRes {
        ok: true,
        message: Some("Saved Boat.dev ACP host configuration".to_owned()),
        data: Value::Null,
    })
}

async fn action_sleep_now<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let _ = sleep(host).await?;
    Ok(UiActionRes {
        ok: true,
        message: Some("Stopped Boat.dev ACP proxy VM (OAuth state preserved)".to_owned()),
        data: Value::Null,
    })
}

async fn action_reset_vm<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let cfg = require_config(host).await?;
    let current = store::get::<BoatAcpVmState, _>(host, NAMESPACE, cfg.state_key()).await?;
    let next_generation = current
        .as_ref()
        .and_then(|state| state.restored_generation)
        .unwrap_or(0)
        .saturating_add(1);
    let reset = BoatAcpVmState {
        restored_generation: Some(next_generation),
        ..Default::default()
    };
    store::put(host, NAMESPACE, cfg.state_key(), &reset).await?;
    emit_host_reset(host).await?;
    Ok(UiActionRes {
        ok: true,
        message: Some(
            "Reset ACP VM binding. The next agent action will provision a fresh VM.".to_owned(),
        ),
        data: json!({ "generation": next_generation }),
    })
}

async fn refresh_registration<H: Host>(host: &H) -> Result<Value, HostError> {
    let cfg = load_effective_config(host).await?;
    register_host_with_mode(host, &cfg, None, ProbeMode::Fresh).await?;
    emit_updated(host).await?;
    Ok(Value::Null)
}

const HOT_ENDPOINT_TRUST_MS: u64 = 25_000;
pub(crate) const MIN_PROXY_IDLE_SECS: u64 = 360;
const FAST_PROBE_WINDOW_MS: u64 = 2_500;
const FAST_PROBE_RETRY_MS: u64 = 150;
const FAST_PROBE_MAX_ATTEMPTS: u64 = 5;
const DEFAULT_PROBE_TIMEOUT_MS: u64 = 4_000;
const FAST_PROBE_ATTEMPT_TIMEOUT_MS: u64 = 1_500;

pub(crate) fn proxy_idle_secs(idle_secs: u64, op_ttl_secs: u64) -> u64 {
    idle_secs.max(op_ttl_secs).max(MIN_PROXY_IDLE_SECS)
}

fn has_ample_lease_margin(
    archive_after_ms: Option<u64>,
    now: u64,
    renew_interval_ms: u64,
    op_ttl_secs: u64,
) -> bool {
    let op_ms = op_ttl_secs.saturating_mul(1_000);
    archive_after_ms.is_some_and(|exp| {
        let rem = exp.saturating_sub(now);
        rem > renew_interval_ms && rem >= op_ms / 2
    })
}

fn is_hot_trusted(
    state: &BoatAcpVmState,
    policy: &LeasePolicy,
    op_ttl_secs: u64,
    release: Option<&crate::release::Release>,
    now: u64,
) -> bool {
    if state.sandbox_id.trim().is_empty() || cached_endpoint_url(state).is_none() {
        return false;
    }
    let Some(identity) = state.identity.as_ref() else {
        return false;
    };
    if release.is_some_and(|next| next.advances(identity)) {
        return false;
    }
    let trust_window_ms = HOT_ENDPOINT_TRUST_MS.min(policy.renew_interval_ms);
    let recently_verified = state.verified_at_ms > 0
        && now
            .checked_sub(state.verified_at_ms)
            .is_some_and(|age| age < trust_window_ms);
    recently_verified
        && has_ample_lease_margin(
            state.archive_after_ms,
            now,
            policy.renew_interval_ms,
            op_ttl_secs,
        )
}

struct CachedEndpointCtx<'a> {
    state: &'a BoatAcpVmState,
    policy: &'a LeasePolicy,
    op_ttl_secs: u64,
    release: Option<&'a crate::release::Release>,
    session_id: Option<&'a str>,
}

enum CachedEndpointCheck {
    Ready(AcpHostEndpoint),
    Woke(AcpHostEndpoint),
    NeedsWake {
        record: SandboxRecord,
        probe_failed: bool,
    },
    Miss,
}

enum ProbeResult {
    Matched(provision::Identity),
    Mismatch,
    Unavailable,
}

struct ProvisionCtx<'a> {
    defer_if_busy: bool,
    cached_state: Option<BoatAcpVmState>,
    prefetched: Option<SandboxRecord>,
    cached_release: Option<crate::release::Release>,
    idle_secs: u64,
    op_ttl_secs: u64,
    policy: LeasePolicy,
    session_id: Option<&'a str>,
    allow_fast_probe: bool,
}

async fn resolve_cached_endpoint<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    ctx: &CachedEndpointCtx<'_>,
) -> Result<CachedEndpointCheck, HostError> {
    let outcome = check_cached_or_direct_resume(host, cfg, ctx).await?;
    if matches!(outcome, CachedEndpointCheck::Woke(_)) {
        let _ = register_host(host, cfg).await;
        let _ = emit_updated(host).await;
    }
    Ok(outcome)
}

async fn ensure_endpoint<H: Host>(
    host: &H,
    req: EnsureAcpEndpointReq,
    defer_if_busy: bool,
) -> Result<Value, HostError> {
    let mut cfg = require_config(host).await?;
    ensure_proxy_token(host, &mut cfg).await?;
    let idle_secs = req.idle_timeout_secs.max(lease::DEFAULT_IDLE_TTL_SECS);
    let policy = LeasePolicy::from_config(&cfg);
    let op_ttl_secs = policy.active_ttl_secs(idle_secs);
    let expected_sha_pinned = provision::resolve_install_spec(&cfg)?
        .expected_sha256
        .is_some();
    let cached_release = if provision::managed(&cfg) {
        crate::release::cached(host).await.release
    } else {
        None
    };
    let cached_state = store::get::<BoatAcpVmState, _>(host, NAMESPACE, cfg.state_key()).await?;
    let session_id = (!req.session_id.trim().is_empty()).then_some(req.session_id.as_str());
    let (prefetched, allow_fast_probe) = if !req.force_refresh && !expected_sha_pinned {
        if let Some(state) = cached_state.as_ref() {
            let check_ctx = CachedEndpointCtx {
                state,
                policy: &policy,
                op_ttl_secs,
                release: cached_release.as_ref(),
                session_id,
            };
            match resolve_cached_endpoint(host, &cfg, &check_ctx).await? {
                CachedEndpointCheck::Ready(endpoint) | CachedEndpointCheck::Woke(endpoint) => {
                    return encode(&endpoint);
                }
                CachedEndpointCheck::NeedsWake {
                    record,
                    probe_failed,
                } => (Some(record), !probe_failed),
                CachedEndpointCheck::Miss => (None, true),
            }
        } else {
            (None, false)
        }
    } else {
        (None, false)
    };
    report_status(host, &cfg, session_id, "Waking Boat.dev VM...").await;
    let ctx = ProvisionCtx {
        defer_if_busy,
        cached_state,
        prefetched,
        cached_release,
        idle_secs: proxy_idle_secs(idle_secs, op_ttl_secs),
        op_ttl_secs,
        policy,
        session_id,
        allow_fast_probe,
    };
    let res = provision_and_expose(host, &cfg, ctx).await;
    let _ = register_host(host, &cfg).await;
    let _ = emit_updated(host).await;
    res
}

async fn peek_endpoint<H: Host>(host: &H) -> Result<Value, HostError> {
    let Ok(cfg) = require_config(host).await else {
        return Ok(Value::Null);
    };
    let Some(endpoint) = peek_cached_endpoint(host, &cfg).await else {
        return Ok(Value::Null);
    };
    encode(&endpoint)
}

async fn peek_cached_endpoint<H: Host>(host: &H, cfg: &BoatAcpConfig) -> Option<AcpHostEndpoint> {
    let state = store::get::<BoatAcpVmState, _>(host, NAMESPACE, cfg.state_key())
        .await
        .ok()
        .flatten()?;
    let expected_sha_pinned = provision::resolve_install_spec(cfg)
        .ok()
        .is_some_and(|spec| spec.expected_sha256.is_some());
    if !expected_sha_pinned {
        let policy = LeasePolicy::from_config(cfg);
        let op_ttl_secs = policy.active_ttl_secs(lease::DEFAULT_IDLE_TTL_SECS);
        let cached_release = if provision::managed(cfg) {
            crate::release::cached(host).await.release
        } else {
            None
        };
        if is_hot_trusted(
            &state,
            &policy,
            op_ttl_secs,
            cached_release.as_ref(),
            now_epoch_ms(),
        ) && let Some(url) = cached_endpoint_url(&state)
        {
            return Some(build_endpoint(cfg, url.to_owned()));
        }
    }
    let (url, _) = active_proxy(host, cfg, &state).await?;
    Some(build_endpoint(cfg, url.to_owned()))
}

async fn active_proxy<'a, H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    state: &'a BoatAcpVmState,
) -> Option<(&'a str, SandboxRecord)> {
    if state.sandbox_id.trim().is_empty() {
        return None;
    }
    let url = cached_endpoint_url(state)?;
    let identity = state.identity.as_ref()?;
    let now = now_epoch_ms();
    let (record_res, probe) = lease::race_guard(
        get_sandbox_record(host, cfg, &state.sandbox_id),
        probe_url(host, cfg, url),
        |res| {
            matches!(
                res,
                Ok(Some(rec))
                    if lease::is_active_state(&rec.state)
                        && !lease::is_record_expired(rec, now)
            )
        },
    )
    .await;
    let record = record_res.ok().flatten()?;
    if !lease::is_active_state(&record.state) || lease::is_record_expired(&record, now) {
        return None;
    }
    if probe.flatten().as_ref() == Some(identity) {
        return Some((url, record));
    }
    None
}

async fn check_cached_or_direct_resume<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    ctx: &CachedEndpointCtx<'_>,
) -> Result<CachedEndpointCheck, HostError> {
    let state = ctx.state;
    let now = now_epoch_ms();
    let likely_asleep = state.archive_after_ms.is_none_or(|exp| exp <= now);
    if likely_asleep
        && let Some(outcome) = try_direct_resume(host, cfg, ctx).await?
    {
        return Ok(outcome);
    }
    try_active_cached_endpoint(host, cfg, ctx).await
}

async fn try_direct_resume<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    ctx: &CachedEndpointCtx<'_>,
) -> Result<Option<CachedEndpointCheck>, HostError> {
    let state = ctx.state;
    let id = state.sandbox_id.trim();
    let Some(url) = cached_endpoint_url(state) else {
        return Ok(None);
    };
    let Some(expected) = state.identity.as_ref() else {
        return Ok(None);
    };
    if id.is_empty() || ctx.release.is_some_and(|next| next.advances(expected)) {
        return Ok(None);
    }
    report_status(host, cfg, ctx.session_id, "Waking Boat.dev VM...").await;
    let scope = Scope::new(host, cfg, None).await?;
    let resume_req = ResumeBoundReq {
        id,
        machine: &cfg.machine_type,
        ttl_secs: ctx.op_ttl_secs,
    };
    let rec = match scope.resume_bound(host, cfg, &resume_req).await {
        Ok(Some(rec)) => rec,
        Ok(None) => return Ok(None),
        Err(err) if is_stopping_conflict_error(&err) => {
            let Some(resumed) =
                wait_and_resume_bound(host, cfg, &scope, &resume_req, ctx.policy).await?
            else {
                return Ok(None);
            };
            resumed
        }
        Err(err) if is_vm_in_use_error(&err) => return Ok(None),
        Err(err) => return Err(err),
    };
    finish_direct_resume(host, cfg, ctx, (rec, url, expected)).await
}

fn is_vm_in_use_error(err: &HostError) -> bool {
    err.code == "lease" && err.message == "VM is in use"
}

async fn wait_and_resume_bound<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    scope: &Scope,
    resume_req: &ResumeBoundReq<'_>,
    policy: &LeasePolicy,
) -> Result<Option<SandboxRecord>, HostError> {
    let Some(current) = scope.inspect(host, cfg, resume_req.id).await? else {
        return Ok(None);
    };
    let settled = if lease::is_stopping_state(&current.state) {
        lease::wait_for_vm_stopped(host, cfg, &current, policy).await?
    } else {
        current
    };
    if lease::is_stopped_state(&settled.state) {
        scope.resume_bound(host, cfg, resume_req).await
    } else {
        Ok(Some(settled))
    }
}

async fn finish_direct_resume<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    ctx: &CachedEndpointCtx<'_>,
    args: (SandboxRecord, &str, &provision::Identity),
) -> Result<Option<CachedEndpointCheck>, HostError> {
    let (rec, url, expected) = args;
    let ready = if lease::is_active_state(&rec.state) {
        rec
    } else if lease::is_waking_state(&rec.state) {
        lease::wait_for_vm_ready(host, cfg, &rec, ctx.policy).await?
    } else {
        return Ok(Some(CachedEndpointCheck::NeedsWake {
            record: rec,
            probe_failed: false,
        }));
    };
    let mut lease_grant = lease::ensure_active_lease(
        host,
        cfg,
        &EnsureLeaseReq {
            sandbox_id: &ready.id,
            record: &ready,
            op_ttl_secs: ctx.op_ttl_secs,
            force_extend: false,
        },
    )
    .await?;
    let mut lease_ctx = LeaseRunCtx {
        sandbox_id: &ready.id,
        lease: &mut lease_grant,
        policy: ctx.policy,
        op_ttl_secs: ctx.op_ttl_secs,
    };
    report_status(host, cfg, ctx.session_id, "Connecting to Boat.dev...").await;
    let probed = lease::run_with_lease_renewal(host, cfg, &mut lease_ctx, async {
        Ok(probe_cached_after_wake(host, cfg, url, expected, ctx.policy).await)
    })
    .await?;
    let Some(identity) = probed else {
        return Ok(Some(CachedEndpointCheck::NeedsWake {
            record: ready,
            probe_failed: true,
        }));
    };
    save_verified_state(
        host,
        cfg,
        (&ready.id, url, identity),
        lease_ctx.lease.effective_deadline_ms,
    )
    .await;
    Ok(Some(CachedEndpointCheck::Woke(build_endpoint(
        cfg,
        url.to_owned(),
    ))))
}

fn cached_endpoint_url(state: &BoatAcpVmState) -> Option<&str> {
    state
        .endpoint_url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
}

async fn save_verified_state<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    info: (&str, &str, provision::Identity),
    deadline_ms: u64,
) {
    let (sandbox_id, url, identity) = info;
    let cached = BoatAcpVmState {
        restored_generation: cfg.restored_generation,
        identity: Some(identity),
        sandbox_id: sandbox_id.to_owned(),
        endpoint_url: Some(url.to_owned()),
        verified_at_ms: now_epoch_ms(),
        archive_after_ms: Some(deadline_ms),
    };
    let _ = store::put(host, NAMESPACE, cfg.state_key(), &cached).await;
}

async fn fetch_record_with_optional_probe<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    ctx: &CachedEndpointCtx<'_>,
    url: &str,
    now: u64,
) -> Result<(Option<SandboxRecord>, Option<ProbeResult>), HostError> {
    let state = ctx.state;
    let can_parallel_probe = state.identity.as_ref().is_some_and(|identity| {
        !ctx.release.is_some_and(|next| next.advances(identity))
            && state.archive_after_ms.is_some_and(|exp| exp > now)
    });
    if !can_parallel_probe {
        return Ok((get_sandbox_record(host, cfg, &state.sandbox_id).await?, None));
    }
    let (record_res, probe) = lease::race_guard(
        get_sandbox_record(host, cfg, &state.sandbox_id),
        probe_url_detail(host, cfg, url, DEFAULT_PROBE_TIMEOUT_MS),
        |res| {
            matches!(
                res,
                Ok(Some(rec))
                    if lease::is_active_state(&rec.state)
                        && !lease::is_record_expired(rec, now)
            )
        },
    )
    .await;
    Ok((record_res?, probe))
}

async fn try_active_cached_endpoint<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    ctx: &CachedEndpointCtx<'_>,
) -> Result<CachedEndpointCheck, HostError> {
    let state = ctx.state;
    if state.sandbox_id.trim().is_empty() {
        return Ok(CachedEndpointCheck::Miss);
    }
    let Some(url) = cached_endpoint_url(state) else {
        return Ok(CachedEndpointCheck::Miss);
    };
    let now = now_epoch_ms();
    if is_hot_trusted(state, ctx.policy, ctx.op_ttl_secs, ctx.release, now) {
        return Ok(CachedEndpointCheck::Ready(build_endpoint(
            cfg,
            url.to_owned(),
        )));
    }
    let (record_opt, prefetched_probe) =
        fetch_record_with_optional_probe(host, cfg, ctx, url, now).await?;
    let Some(record) = record_opt else {
        return Ok(CachedEndpointCheck::Miss);
    };
    if !lease::is_active_state(&record.state) || lease::is_record_expired(&record, now) {
        return Ok(CachedEndpointCheck::NeedsWake {
            record,
            probe_failed: false,
        });
    }
    let Some(identity) = state.identity.as_ref() else {
        return Ok(CachedEndpointCheck::NeedsWake {
            record,
            probe_failed: true,
        });
    };
    if ctx.release.is_some_and(|next| next.advances(identity)) {
        return Ok(CachedEndpointCheck::NeedsWake {
            record,
            probe_failed: true,
        });
    }
    let probe = match prefetched_probe {
        Some(res) => res,
        None => probe_url_detail(host, cfg, url, DEFAULT_PROBE_TIMEOUT_MS).await,
    };
    let ProbeResult::Matched(live) = probe else {
        return Ok(CachedEndpointCheck::NeedsWake {
            record,
            probe_failed: true,
        });
    };
    if &live != identity {
        return Ok(CachedEndpointCheck::NeedsWake {
            record,
            probe_failed: true,
        });
    }
    let endpoint = finish_active_cached_endpoint(host, cfg, ctx, &record, (url, live)).await?;
    Ok(CachedEndpointCheck::Ready(endpoint))
}

async fn finish_active_cached_endpoint<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    ctx: &CachedEndpointCtx<'_>,
    record: &SandboxRecord,
    target: (&str, provision::Identity),
) -> Result<AcpHostEndpoint, HostError> {
    let (url, live_identity) = target;
    let now = now_epoch_ms();
    let op_ms = ctx.op_ttl_secs.saturating_mul(1_000);
    let hot_window_ms = (op_ms / 2)
        .clamp(20_000, 45_000)
        .min(ctx.policy.renew_interval_ms);
    let lease_fresh = has_ample_lease_margin(
        record.archive_after_ms,
        now,
        ctx.policy.renew_interval_ms,
        ctx.op_ttl_secs,
    );
    if ctx.state.verified_at_ms > 0
        && now.saturating_sub(ctx.state.verified_at_ms) < hot_window_ms
        && lease_fresh
    {
        if ctx.state.identity.as_ref() != Some(&live_identity) {
            let deadline = record.archive_after_ms.unwrap_or(now.saturating_add(op_ms));
            save_verified_state(host, cfg, (&ctx.state.sandbox_id, url, live_identity), deadline)
                .await;
        }
        return Ok(build_endpoint(cfg, url.to_owned()));
    }
    let grant = lease::extend_lease(host, cfg, &ctx.state.sandbox_id, ctx.op_ttl_secs).await?;
    save_verified_state(
        host,
        cfg,
        (&ctx.state.sandbox_id, url, live_identity),
        grant.effective_deadline_ms,
    )
    .await;
    Ok(build_endpoint(cfg, url.to_owned()))
}

async fn probe_url_detail<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    base_url: &str,
    timeout_ms: u64,
) -> ProbeResult {
    let token = cfg.proxy_token.trim();
    let local = base_url
        .strip_prefix("http://127.0.0.1:")
        .and_then(|s| s.split('/').next()?.parse::<u16>().ok())
        .is_some();
    if token.is_empty() || !(base_url.starts_with("https://") || local) {
        return ProbeResult::Unavailable;
    }
    let url = format!("{}/health", base_url.trim_end_matches('/'));
    let headers = BTreeMap::from([("authorization".to_owned(), format!("Bearer {token}"))]);
    let req = HttpRequest {
        method: "GET".to_owned(),
        url,
        headers,
        body: None,
        timeout_ms: Some(timeout_ms),
    };
    let Ok(resp) = call_json::<_, _, HttpResponse>(host, services::HTTP, "request", &req).await
    else {
        return ProbeResult::Unavailable;
    };
    if resp.status != 200 {
        return ProbeResult::Unavailable;
    }
    match provision::Identity::parse(&resp.body) {
        Some(id) => ProbeResult::Matched(id),
        None => ProbeResult::Mismatch,
    }
}

async fn probe_url<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    base_url: &str,
) -> Option<provision::Identity> {
    probe_url_with_timeout(host, cfg, base_url, DEFAULT_PROBE_TIMEOUT_MS).await
}

async fn probe_url_with_timeout<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    base_url: &str,
    timeout_ms: u64,
) -> Option<provision::Identity> {
    match probe_url_detail(host, cfg, base_url, timeout_ms).await {
        ProbeResult::Matched(id) => Some(id),
        ProbeResult::Mismatch | ProbeResult::Unavailable => None,
    }
}

async fn probe_cached_after_wake<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    base_url: &str,
    expected: &provision::Identity,
    policy: &LeasePolicy,
) -> Option<provision::Identity> {
    let started_ms = now_epoch_ms();
    let base_delay_ms = policy.ready_poll_interval_ms.clamp(1, FAST_PROBE_RETRY_MS);
    for attempt in 0..FAST_PROBE_MAX_ATTEMPTS {
        match probe_url_detail(host, cfg, base_url, FAST_PROBE_ATTEMPT_TIMEOUT_MS).await {
            ProbeResult::Matched(live) if &live == expected => return Some(live),
            ProbeResult::Matched(_) | ProbeResult::Mismatch => return None,
            ProbeResult::Unavailable => {}
        }
        let elapsed = now_epoch_ms().saturating_sub(started_ms);
        if attempt + 1 >= FAST_PROBE_MAX_ATTEMPTS || elapsed >= FAST_PROBE_WINDOW_MS {
            return None;
        }
        let remaining = FAST_PROBE_WINDOW_MS.saturating_sub(elapsed);
        let delay = lease::poll_backoff_ms(base_delay_ms, attempt).min(remaining);
        lease::sleep_ms(delay).await;
    }
    None
}

fn build_endpoint(cfg: &BoatAcpConfig, hosted_url: String) -> AcpHostEndpoint {
    let mut headers = BTreeMap::new();
    if !cfg.proxy_token.trim().is_empty() {
        headers.insert(
            "authorization".to_owned(),
            format!("Bearer {}", cfg.proxy_token.trim()),
        );
    }
    AcpHostEndpoint {
        host_id: HOST_ID.to_owned(),
        endpoint_url: hosted_url,
        headers,
        ephemeral: true,
    }
}

async fn deploy_and_expose_proxy<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    opts: &provision::EnsureProxyOpts<'_>,
    lease_ctx: &mut LeaseRunCtx<'_>,
    cached_url: Option<String>,
) -> Result<(provision::Identity, String), HostError> {
    if let Some(existing_url) = cached_url {
        let identity = ensure_proxy_with_recovery(host, cfg, opts, lease_ctx).await?;
        report_status(host, cfg, opts.session_id, "Connecting to Boat.dev...").await;
        if probe_url(host, cfg, &existing_url).await.as_ref() == Some(&identity) {
            return Ok((identity, existing_url));
        }
        let fresh_url = expose_proxy_port(host, cfg, opts.sandbox_id).await?;
        verify_hosted_route(host, cfg, &fresh_url, &identity).await?;
        return Ok((identity, fresh_url));
    }
    let (identity_res, url_res) = lease::join_both(
        ensure_proxy_with_recovery(host, cfg, opts, lease_ctx),
        expose_proxy_port(host, cfg, opts.sandbox_id),
    )
    .await;
    let identity = identity_res?;
    let fresh_url = url_res?;
    report_status(host, cfg, opts.session_id, "Connecting to Boat.dev...").await;
    verify_hosted_route(host, cfg, &fresh_url, &identity).await?;
    Ok((identity, fresh_url))
}

async fn provision_and_expose<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    mut ctx: ProvisionCtx<'_>,
) -> Result<Value, HostError> {
    let (sandbox_id, mut lease_grant) =
        ensure_vm_running_with_lease(host, cfg, &mut ctx).await?;
    let mut lease_ctx = LeaseRunCtx {
        sandbox_id: &sandbox_id,
        lease: &mut lease_grant,
        policy: &ctx.policy,
        op_ttl_secs: ctx.op_ttl_secs,
    };
    if ctx.allow_fast_probe
        && let Some(endpoint) =
            try_fast_wake_endpoint(host, cfg, &ctx, &sandbox_id, &mut lease_ctx).await?
    {
        return encode(&endpoint);
    }
    let release = if provision::managed(cfg) {
        crate::release::latest(host, false).await
    } else {
        None
    };
    let opts = provision::EnsureProxyOpts {
        defer_if_busy: ctx.defer_if_busy,
        release: release.as_ref(),
        sandbox_id: &sandbox_id,
        idle_secs: ctx.idle_secs,
        session_id: ctx.session_id,
    };
    let cached_url = ctx
        .cached_state
        .as_ref()
        .filter(|s| s.sandbox_id == sandbox_id)
        .and_then(cached_endpoint_url)
        .map(str::to_owned);
    let (identity, hosted_url) =
        deploy_and_expose_proxy(host, cfg, &opts, &mut lease_ctx, cached_url).await?;
    save_verified_state(
        host,
        cfg,
        (&sandbox_id, &hosted_url, identity),
        lease_grant.effective_deadline_ms,
    )
    .await;
    encode(&build_endpoint(cfg, hosted_url))
}

async fn verify_hosted_route<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    hosted_url: &str,
    identity: &provision::Identity,
) -> Result<(), HostError> {
    if probe_url(host, cfg, hosted_url).await.as_ref() != Some(identity) {
        return Err(HostError::new(
            "boat_acp_route",
            "Hosted proxy identity did not match authenticated loopback health",
        ));
    }
    Ok(())
}

async fn try_fast_wake_endpoint<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    ctx: &ProvisionCtx<'_>,
    sandbox_id: &str,
    lease_ctx: &mut LeaseRunCtx<'_>,
) -> Result<Option<AcpHostEndpoint>, HostError> {
    let Some(state) = ctx.cached_state.as_ref() else {
        return Ok(None);
    };
    if state.sandbox_id != sandbox_id {
        return Ok(None);
    }
    let Some(url) = state
        .endpoint_url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
    else {
        return Ok(None);
    };
    let Some(expected) = state.identity.as_ref() else {
        return Ok(None);
    };
    if ctx
        .cached_release
        .as_ref()
        .is_some_and(|next| next.advances(expected))
    {
        return Ok(None);
    }
    report_status(host, cfg, ctx.session_id, "Connecting to Boat.dev...").await;
    let probed = lease::run_with_lease_renewal(host, cfg, lease_ctx, async {
        Ok(probe_cached_after_wake(host, cfg, url, expected, &ctx.policy).await)
    })
    .await?;
    let Some(identity) = probed else {
        return Ok(None);
    };
    let cached = BoatAcpVmState {
        restored_generation: cfg.restored_generation,
        identity: Some(identity),
        sandbox_id: sandbox_id.to_owned(),
        endpoint_url: Some(url.to_owned()),
        verified_at_ms: now_epoch_ms(),
        archive_after_ms: Some(lease_ctx.lease.effective_deadline_ms),
    };
    let _ = store::put(host, NAMESPACE, cfg.state_key(), &cached).await;
    Ok(Some(build_endpoint(cfg, url.to_owned())))
}

async fn ensure_proxy_with_recovery<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    opts: &provision::EnsureProxyOpts<'_>,
    lease_ctx: &mut LeaseRunCtx<'_>,
) -> Result<provision::Identity, HostError> {
    let first = lease::run_with_lease_renewal(
        host,
        cfg,
        lease_ctx,
        provision::ensure_proxy_ready(host, cfg, opts),
    )
    .await;
    match first {
        Ok(identity) => Ok(identity),
        Err(err) if err.code == "boat_sandbox_unresponsive" => {
            report_status(
                host,
                cfg,
                opts.session_id,
                "Restarting unresponsive Boat.dev VM...",
            )
            .await;
            let ready = restart_sandbox(
                host,
                cfg,
                opts.sandbox_id,
                lease_ctx.op_ttl_secs,
                lease_ctx.policy,
            )
            .await?;
            *lease_ctx.lease = lease::ensure_active_lease(
                host,
                cfg,
                &EnsureLeaseReq {
                    sandbox_id: opts.sandbox_id,
                    record: &ready,
                    op_ttl_secs: lease_ctx.op_ttl_secs,
                    force_extend: false,
                },
            )
            .await?;
            lease::run_with_lease_renewal(
                host,
                cfg,
                lease_ctx,
                provision::ensure_proxy_ready(host, cfg, opts),
            )
            .await
        }
        Err(err) => Err(err),
    }
}

async fn restart_sandbox<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    sandbox_id: &str,
    ttl_seconds: u64,
    policy: &LeasePolicy,
) -> Result<SandboxRecord, HostError> {
    let record = get_sandbox_record(host, cfg, sandbox_id)
        .await?
        .ok_or_else(|| HostError::new("boat_vm_not_found", "VM disappeared during recovery"))?;
    if let Some(stopped) = stop_sandbox(host, cfg, sandbox_id).await?
        && lease::is_stopping_state(&stopped.state)
    {
        let _ = lease::wait_for_vm_stopped(host, cfg, &record, policy).await?;
    }
    if let Some(mut resumed) =
        resume_sandbox(host, cfg, sandbox_id, &cfg.machine_type, ttl_seconds).await?
        && lease::is_active_state(&resumed.state)
    {
        resumed.labels = record.labels;
        return Ok(resumed);
    }
    lease::wait_for_vm_ready(host, cfg, &record, policy).await
}

pub(crate) async fn report_status<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    session_id: Option<&str>,
    detail: &str,
) {
    let _ = register_host_with_detail(host, cfg, Some(detail.to_owned())).await;
    if let Some(sid) = session_id.filter(|s| !s.trim().is_empty())
        && let Some(mut status) = running_session_status(host, sid).await
    {
        status["external"] = json!(true);
        status["detail"] = json!(detail);
        let _ = store::put(host, "loop_status", sid, &status).await;
    }
    let _ = emit_updated(host).await;
}

async fn running_session_status<H: Host>(host: &H, session_id: &str) -> Option<Value> {
    let value = store::get::<Value, _>(host, "loop_status", session_id)
        .await
        .ok()
        .flatten()?;
    (value.get("running").and_then(Value::as_bool) == Some(true)).then_some(value)
}

async fn ensure_proxy_token<H: Host>(host: &H, cfg: &mut BoatAcpConfig) -> Result<(), HostError> {
    if !cfg.proxy_token.trim().is_empty() {
        return Ok(());
    }
    let deployment = cfg.deployment(host).await?;
    let token = format!(
        "nacp_{}",
        nacho_boat_client::ownership::digest(format!(
            "nacho-acp:{deployment}:{}",
            cfg.api_key.trim()
        ))
    );
    if cfg.separate_local {
        store::put(host, NAMESPACE, "local_proxy_token", &token).await?;
        cfg.proxy_token = token;
        return Ok(());
    }
    let mut stored = store::get::<BoatAcpConfig, _>(host, NAMESPACE, CONFIG_KEY)
        .await?
        .unwrap_or_default();
    stored.proxy_token = token.clone();
    store::put(host, NAMESPACE, CONFIG_KEY, &stored).await?;
    cfg.proxy_token = token;
    Ok(())
}

async fn acquire_or_reuse_vm<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    ctx: &mut ProvisionCtx<'_>,
) -> Result<(SandboxRecord, bool), HostError> {
    let cached = ctx
        .cached_state
        .as_ref()
        .map(|vm| vm.sandbox_id.as_str())
        .filter(|id| !id.is_empty());
    let had_cached = cached.is_some();
    if let Some(record) = ctx.prefetched.take() {
        return Ok((record, had_cached));
    }
    let scope = Scope::new(host, cfg, None).await?;
    let mut body =
        json!({"name":"Nacho ACP Proxy","type":cfg.machine_type,"ttlSeconds":ctx.op_ttl_secs});
    if let Some(snapshot) = cfg
        .snapshot_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        body["from"] = json!(snapshot);
    }
    let record = scope.acquire(host, cfg, cached, body).await?;
    if !had_cached {
        store::put(
            host,
            NAMESPACE,
            cfg.state_key(),
            &BoatAcpVmState {
                sandbox_id: record.id.clone(),
                ..Default::default()
            },
        )
        .await?;
    }
    Ok((record, had_cached))
}

async fn wake_vm_to_ready<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    record: SandboxRecord,
    policy: &LeasePolicy,
    op_ttl_secs: u64,
) -> Result<(SandboxRecord, bool), HostError> {
    if lease::is_stopping_state(&record.state) {
        return wake_stopping_vm(host, cfg, record, policy, op_ttl_secs).await;
    }
    let sleeping = lease::is_stopped_state(&record.state);
    let resumed = if sleeping {
        resume_sandbox(host, cfg, &record.id, &cfg.machine_type, op_ttl_secs).await?
    } else {
        None
    };
    finish_wake_record(host, cfg, record, resumed, (sleeping, policy)).await
}

async fn wake_stopping_vm<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    record: SandboxRecord,
    policy: &LeasePolicy,
    op_ttl_secs: u64,
) -> Result<(SandboxRecord, bool), HostError> {
    match resume_sandbox(host, cfg, &record.id, &cfg.machine_type, op_ttl_secs).await {
        Ok(resumed) => return finish_wake_record(host, cfg, record, resumed, (true, policy)).await,
        Err(err) if is_stopping_conflict_error(&err) => {}
        Err(err) => return Err(err),
    }
    let settled = lease::wait_for_vm_stopped(host, cfg, &record, policy).await?;
    let sleeping = lease::is_stopped_state(&settled.state);
    let resumed = if sleeping {
        resume_sandbox(host, cfg, &settled.id, &cfg.machine_type, op_ttl_secs).await?
    } else {
        None
    };
    finish_wake_record(host, cfg, settled, resumed, (sleeping, policy)).await
}

async fn finish_wake_record<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    record: SandboxRecord,
    resumed: Option<SandboxRecord>,
    opts: (bool, &LeasePolicy),
) -> Result<(SandboxRecord, bool), HostError> {
    let (sleeping, policy) = opts;
    let ready = match resumed {
        Some(mut rec) if lease::is_active_state(&rec.state) => {
            rec.labels = record.labels;
            rec
        }
        _ if sleeping || lease::is_waking_state(&record.state) => {
            lease::wait_for_vm_ready(host, cfg, &record, policy).await?
        }
        _ if lease::is_active_state(&record.state) => record,
        _ => {
            return Err(HostError::new(
                "boat_vm_not_ready",
                "Boat VM cannot be acquired",
            ));
        }
    };
    Ok((ready, sleeping))
}

async fn ensure_vm_running_with_lease<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    ctx: &mut ProvisionCtx<'_>,
) -> Result<(String, LeaseGrant), HostError> {
    let (record, had_cached) = acquire_or_reuse_vm(host, cfg, ctx).await?;
    let sandbox_id = record.id.clone();
    let (ready, sleeping) =
        wake_vm_to_ready(host, cfg, record, &ctx.policy, ctx.op_ttl_secs).await?;
    let grant = lease::ensure_active_lease(
        host,
        cfg,
        &EnsureLeaseReq {
            sandbox_id: &sandbox_id,
            record: &ready,
            op_ttl_secs: ctx.op_ttl_secs,
            force_extend: had_cached && !sleeping,
        },
    )
    .await?;
    Ok((sandbox_id, grant))
}

async fn expose_proxy_port<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    sandbox_id: &str,
) -> Result<String, HostError> {
    let path = format!("/sandboxes/{sandbox_id}/host");
    let body = json!({
        "port": cfg.proxy_port,
        "public": true,
        "localhost": true,
        "title": "Nacho ACP Proxy",
    });
    let res = boat_json(host, cfg, "POST", &path, Some(body)).await?;
    res.get("url")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| HostError::new("boat_acp", "Boat /host did not return an HTTPS url"))
}

async fn sleep<H: Host>(host: &H) -> Result<Value, HostError> {
    let Ok(cfg) = require_config(host).await else {
        return Ok(Value::Null);
    };
    if let Some(state) = store::get::<BoatAcpVmState, _>(host, NAMESPACE, cfg.state_key()).await?
        && !state.sandbox_id.is_empty()
    {
        if get_sandbox_record(host, &cfg, &state.sandbox_id)
            .await?
            .is_none()
        {
            return Ok(Value::Null);
        }
        stop_sandbox(host, &cfg, &state.sandbox_id).await?;
        let sleeping = BoatAcpVmState {
            restored_generation: state.restored_generation,
            sandbox_id: state.sandbox_id,
            endpoint_url: state.endpoint_url,
            verified_at_ms: 0,
            archive_after_ms: None,
            identity: state.identity,
        };
        let _ = store::put(host, NAMESPACE, cfg.state_key(), &sleeping).await;
    }
    Ok(Value::Null)
}

async fn get_sandbox_record<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    sandbox_id: &str,
) -> Result<Option<SandboxRecord>, HostError> {
    Scope::new(host, cfg, None)
        .await?
        .inspect(host, cfg, sandbox_id)
        .await
}

async fn load_effective_config<H: Host>(host: &H) -> Result<BoatAcpConfig, HostError> {
    let mut cfg = store::get::<BoatAcpConfig, _>(host, NAMESPACE, CONFIG_KEY)
        .await?
        .unwrap_or_default();
    if cfg.api_key.trim().is_empty()
        && let Some(shared) = store::get::<Connection, _>(
            host,
            nacho_boat_client::CONNECTION_NAMESPACE,
            nacho_boat_client::CONNECTION_KEY,
        )
        .await?
        && !shared.api_key.trim().is_empty()
    {
        cfg.connection.api_key = shared.api_key;
        cfg.connection.api_base = shared.api_base;
        if cfg.org.is_none() {
            cfg.connection.org = shared.org;
        }
        if cfg.deployment_id.is_none() {
            cfg.connection.deployment_id = shared.deployment_id;
        }
    }
    if !cfg.api_key.trim().is_empty()
        && store::get::<bool, _>(host, "runtimes", "separate_local_acp")
            .await?
            .unwrap_or(false)
    {
        let id = Connection::default().deployment(host).await?;
        cfg.separate_local = true;
        cfg.connection.deployment_id = Some(format!("local-{id}"));
        cfg.proxy_token = store::get(host, NAMESPACE, "local_proxy_token")
            .await?
            .unwrap_or_default();
    }
    Ok(cfg)
}

impl BoatAcpConfig {
    fn state_key(&self) -> &'static str {
        if self.separate_local {
            "local_vm_state"
        } else {
            STATE_KEY
        }
    }
}

async fn require_config<H: Host>(host: &H) -> Result<BoatAcpConfig, HostError> {
    let cfg = load_effective_config(host).await?;
    if cfg.api_key.trim().is_empty() {
        return Err(HostError::new(
            "boat_acp_unconfigured",
            "Configure BOAT_API_KEY in Settings -> Sandboxes or ACP Agents first.",
        ));
    }
    let mut cfg = cfg;
    if let Some(generation) = store::get::<BoatAcpVmState, _>(host, NAMESPACE, cfg.state_key())
        .await?
        .and_then(|state| state.restored_generation)
    {
        cfg.connection.generation = generation;
        cfg.restored_generation = Some(generation);
    }
    Ok(cfg)
}

async fn register_host<H: Host>(host: &H, cfg: &BoatAcpConfig) -> Result<(), HostError> {
    register_host_with_mode(host, cfg, None, ProbeMode::Cached).await
}

async fn register_host_with_detail<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    detail_override: Option<String>,
) -> Result<(), HostError> {
    register_host_with_mode(host, cfg, detail_override, ProbeMode::Cached).await
}

async fn register_host_with_mode<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    detail_override: Option<String>,
    mode: ProbeMode,
) -> Result<(), HostError> {
    let local = !cfg.api_key.trim().is_empty();
    let refresh = (mode == ProbeMode::Boot).then_some((ID, PROBE_REFRESH_TOPIC));
    let cloud = !local
        && Pool::ready_descriptor_with_mode(host, services::ACP_REMOTE, mode, refresh)
            .await
            .is_some();
    let ready = local || cloud;
    let desc = AcpHostDescriptor {
        id: HOST_ID.to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        label: "Boat.dev".to_owned(),
        icon: nacho_boat_client::ICON_SVG.to_owned(),
        description: "Persistent VMs · runs agents".to_owned(),
        connection_id: Some("boat".to_owned()),
        kind: AcpHostKind::OnDemand,
        priority: 90,
        enabled: true,
        readiness: if ready {
            AcpHostReadiness::Ready
        } else {
            AcpHostReadiness::NeedsSetup
        },
        status_detail: detail_override.or_else(|| {
            Some(if cloud {
                "Ready · Managed by Cloud".to_owned()
            } else if local {
                format!(
                    "Ready · Boat {} VM (auto-reuses Boat sandbox key)",
                    cfg.machine_type
                )
            } else {
                "Configure Boat API key here or in Settings -> Sandboxes".to_owned()
            })
        }),
        config_fields: boat_config_fields(cfg),
        actions: boat_actions(),
    };
    let _ = call_void(
        host,
        services::ACP_REMOTE,
        "register_host",
        &RegisterAcpHostReq { host: desc },
    )
    .await;
    Ok(())
}

fn boat_actions() -> Vec<AcpActionButton> {
    vec![
        backups::button(),
        AcpActionButton {
            id: "sleep-boat-acp".to_owned(),
            label: "Stop ACP VM".to_owned(),
            action: "sleep_now".to_owned(),
            icon: Some("moon".to_owned()),
            payload: None,
        },
        AcpActionButton {
            id: "reset-boat-acp".to_owned(),
            label: "Recreate ACP VM".to_owned(),
            action: "reset_vm".to_owned(),
            icon: Some("refresh-cw".to_owned()),
            payload: None,
        },
    ]
}

fn boat_config_fields(cfg: &BoatAcpConfig) -> Vec<AcpConfigField> {
    vec![
        AcpConfigField {
            key: "snapshot_name".to_owned(),
            label: "Snapshot (optional)".to_owned(),
            placeholder: "Saved Boat snapshot with pre-logged-in CLIs".to_owned(),
            action: "set_field".to_owned(),
            secret: false,
            current_value: cfg.snapshot_name.clone(),
        },
        AcpConfigField {
            key: "proxy_binary_url".to_owned(),
            label: "Custom Runtime URL (optional)".to_owned(),
            placeholder: "Optional binary URL (supports {arch})".to_owned(),
            action: "set_field".to_owned(),
            secret: false,
            current_value: cfg.proxy_binary_url.clone(),
        },
        AcpConfigField {
            key: "proxy_binary_sha256".to_owned(),
            label: "Custom Runtime SHA-256 (optional)".to_owned(),
            placeholder: "Optional 64-hex SHA-256 digest override".to_owned(),
            action: "set_field".to_owned(),
            secret: false,
            current_value: cfg.proxy_binary_sha256.clone(),
        },
        AcpConfigField {
            key: "proxy_token".to_owned(),
            label: "Proxy Token".to_owned(),
            placeholder: "Optional Bearer token for nacho-acp-proxy".to_owned(),
            action: "set_field".to_owned(),
            secret: true,
            current_value: None,
        },
    ]
}

fn extract_field(payload: &Value, field_id: &str, key: &str) -> Option<String> {
    if let Some(val) = payload.get(key).and_then(Value::as_str) {
        let t = val.trim();
        if !t.is_empty() {
            return Some(t.to_owned());
        }
    }
    payload
        .get("fields")
        .and_then(|f| {
            f.get(field_id)
                .or_else(|| f.get(key))
                .or_else(|| f.as_object().and_then(|obj| obj.values().next()))
        })
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

async fn emit_updated<H: Host>(host: &H) -> Result<(), HostError> {
    let _ = host.emit(topics::UPDATES_CHANGED, Value::Null).await;
    host.emit(
        topics::UI_UPDATED,
        json!({ "kind": "acp_remote", "host_id": HOST_ID }),
    )
    .await
}

async fn emit_host_reset<H: Host>(host: &H) -> Result<(), HostError> {
    let _ = host.emit(topics::UPDATES_CHANGED, Value::Null).await;
    host.emit(
        topics::UI_UPDATED,
        json!({ "kind": "acp_remote", "host_id": HOST_ID, "host_reset": true }),
    )
    .await
}

fn unknown(service: &str, method: &str) -> HostError {
    HostError::new(
        "unknown_method",
        format!("unsupported call {service}.{method}"),
    )
}

impl std::ops::Deref for BoatAcpConfig {
    type Target = nacho_boat_client::Connection;
    fn deref(&self) -> &Self::Target {
        &self.connection
    }
}

async fn cloud_selected<H: Host>(host: &H) -> Result<bool, HostError> {
    Ok(store::get::<String, _>(host, "runtimes", "default")
        .await?
        .is_some_and(|id| id != "local"))
}

async fn operation_pool(host: &impl Host) -> Result<Option<Pool>, HostError> {
    Pool::for_operation(host, services::ACP_REMOTE, load_effective_config(host)).await
}
