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
use crate::manifest::{
    BOAT_SANDBOX_SERVICE, CONFIG_KEY, DEFAULT_API_BASE, DEFAULT_MACHINE_TYPE, DEFAULT_PROXY_PORT,
    HOST_ID, ID, NAMESPACE, SERVICE, STATE_KEY,
};
use crate::provision;
use crate::store;

const ICON_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M12 10.189V14"/><path d="M12 2v3"/><path d="M19 13V7a2 2 0 0 0-2-2H7a2 2 0 0 0-2 2v6"/><path d="M19.38 20A11.6 11.6 0 0 0 21 14l-8.188-3.639a2 2 0 0 0-1.624 0L3 14a11.6 11.6 0 0 0 2.81 7.76"/><path d="M2 21c.6.5 1.2 1 2.5 1 2.5 0 2.5-2 5-2 1.3 0 1.9.5 2.5 1s1.2 1 2.5 1c2.5 0 2.5-2 5-2 1.3 0 1.9.5 2.5 1"/></svg>"#;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct BoatAcpConfig {
    #[serde(default)]
    pub api_key: String,
    #[serde(default = "default_api_base")]
    pub api_base: String,
    #[serde(default = "default_machine")]
    pub machine_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_name: Option<String>,
    #[serde(default = "default_port")]
    pub proxy_port: u16,
    #[serde(default = "default_start_cmd")]
    pub start_command: String,
    #[serde(default)]
    pub proxy_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_binary_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_source_ref: Option<String>,
}

impl Default for BoatAcpConfig {
    fn default() -> Self {
        Self {
            api_key: String::new(),
            api_base: default_api_base(),
            machine_type: default_machine(),
            snapshot_name: None,
            proxy_port: default_port(),
            start_command: default_start_cmd(),
            proxy_token: String::new(),
            proxy_channel: None,
            proxy_binary_url: None,
            proxy_source_ref: None,
        }
    }
}

fn default_api_base() -> String {
    DEFAULT_API_BASE.to_owned()
}

fn default_machine() -> String {
    DEFAULT_MACHINE_TYPE.to_owned()
}

fn default_port() -> u16 {
    DEFAULT_PROXY_PORT
}

fn default_start_cmd() -> String {
    "nacho-acp-proxy".to_owned()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct BoatAcpVmState {
    sandbox_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    endpoint_url: Option<String>,
    #[serde(default)]
    verified_at_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BoatAcpSyncPayload {
    #[serde(flatten)]
    config: BoatAcpConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sandbox_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    endpoint_url: Option<String>,
    #[serde(default)]
    verified_at_ms: u64,
}

#[derive(Debug, Deserialize)]
struct SharedBoatCfg {
    #[serde(default)]
    api_key: String,
    #[serde(default)]
    api_base: Option<String>,
}

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    let cfg = load_effective_config(host).await?;
    register_host(host, &cfg).await
}

#[cfg(feature = "native")]
pub(crate) async fn unmount<H: Host>(host: &H) -> Result<(), HostError> {
    let req = nacho_contracts::acp_remote::UnregisterAcpHostReq {
        id: HOST_ID.to_owned(),
    };
    let _ = call_void(host, services::ACP_REMOTE, "unregister_host", &req).await;
    Ok(())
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
    match method {
        "ensure_endpoint" => ensure_endpoint(host, decode(input)?).await,
        "peek_endpoint" => peek_endpoint(host).await,
        "sleep" => sleep(host).await,
        "refresh" => refresh_registration(host).await,
        "persist_auth" => persist_auth(host).await,
        "export_config" => export_config(host).await,
        "import_config" => import_config(host, input).await,
        "ui_action" => ui_action(host, decode(input)?).await,
        "set_field" => encode(&action_set_field(host, &input).await?),
        "sleep_now" => encode(&action_sleep_now(host).await?),
        _ => Err(unknown(SERVICE, method)),
    }
}

async fn ui_action<H: Host>(host: &H, req: UiActionReq) -> Result<Value, HostError> {
    let res = match req.action_id.as_str() {
        "set_field" => action_set_field(host, &req.payload).await?,
        "sleep_now" => action_sleep_now(host).await?,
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
        "proxy_token" => cfg.proxy_token = val,
        "proxy_channel" => {
            cfg.proxy_channel = (!val.is_empty()).then_some(val);
        }
        "proxy_binary_url" => {
            cfg.proxy_binary_url = (!val.is_empty()).then_some(val);
        }
        "proxy_source_ref" => {
            cfg.proxy_source_ref = (!val.is_empty()).then_some(val);
        }
        "api_key" => cfg.api_key = val,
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

async fn refresh_registration<H: Host>(host: &H) -> Result<Value, HostError> {
    let cfg = load_effective_config(host).await?;
    register_host(host, &cfg).await?;
    emit_updated(host).await?;
    Ok(Value::Null)
}

async fn persist_auth<H: Host>(host: &H) -> Result<Value, HostError> {
    let Ok(cfg) = require_config(host).await else {
        return Ok(Value::Null);
    };
    let Some(snapshot_name) = cfg.snapshot_name.as_deref().filter(|s| !s.trim().is_empty()) else {
        return Ok(Value::Null);
    };
    let Ok(Some(state)) = store::get::<BoatAcpVmState, _>(host, NAMESPACE, STATE_KEY).await else {
        return Ok(Value::Null);
    };
    if state.sandbox_id.is_empty() {
        return Ok(Value::Null);
    }
    let path = format!("/sandboxes/{}/snapshots", state.sandbox_id);
    let _ = boat_json(host, &cfg, "POST", &path, Some(json!({ "name": snapshot_name }))).await;
    Ok(Value::Null)
}

async fn export_config<H: Host>(host: &H) -> Result<Value, HostError> {
    let mut cfg = load_effective_config(host).await?;
    if cfg.api_key.trim().is_empty() {
        return Ok(Value::Null);
    }
    if cfg.proxy_source_ref.is_none()
        && cfg.proxy_channel.as_deref() != Some("release")
        && let Some(branch) = provision::detect_native_checkout_branch()
        && branch != "main"
    {
        cfg.proxy_source_ref = Some(branch);
    }
    let vm_state = store::get::<BoatAcpVmState, _>(host, NAMESPACE, STATE_KEY)
        .await
        .ok()
        .flatten();
    let sandbox_id = vm_state
        .as_ref()
        .map(|s| s.sandbox_id.clone())
        .filter(|id| !id.trim().is_empty());
    let endpoint_url = vm_state
        .as_ref()
        .and_then(|s| s.endpoint_url.clone())
        .filter(|u| !u.trim().is_empty());
    let verified_at_ms = vm_state.as_ref().map_or(0, |s| s.verified_at_ms);
    encode(&BoatAcpSyncPayload {
        config: cfg,
        sandbox_id,
        endpoint_url,
        verified_at_ms,
    })
}

async fn import_config<H: Host>(host: &H, input: Value) -> Result<Value, HostError> {
    if input.is_null() {
        return Ok(Value::Null);
    }
    let synced: BoatAcpSyncPayload = decode(input)?;
    store::put(host, NAMESPACE, CONFIG_KEY, &synced.config).await?;
    if let Some(sandbox_id) = synced.sandbox_id.filter(|id| !id.trim().is_empty()) {
        let existing = store::get::<BoatAcpVmState, _>(host, NAMESPACE, STATE_KEY)
            .await
            .ok()
            .flatten();
        let keep_local = existing
            .as_ref()
            .is_some_and(|st| st.sandbox_id == sandbox_id && st.verified_at_ms > synced.verified_at_ms);
        let next = if keep_local {
            existing.unwrap_or(BoatAcpVmState {
                sandbox_id,
                endpoint_url: synced.endpoint_url,
                verified_at_ms: synced.verified_at_ms,
            })
        } else {
            BoatAcpVmState {
                sandbox_id,
                endpoint_url: synced.endpoint_url,
                verified_at_ms: synced.verified_at_ms,
            }
        };
        store::put(host, NAMESPACE, STATE_KEY, &next).await?;
    }
    register_host(host, &synced.config).await?;
    Ok(Value::Null)
}

async fn ensure_endpoint<H: Host>(
    host: &H,
    req: EnsureAcpEndpointReq,
) -> Result<Value, HostError> {
    let mut cfg = require_config(host).await?;
    ensure_proxy_token(host, &mut cfg).await?;
    let ttl = req.idle_timeout_secs.max(60);
    if !req.force_refresh
        && let Some(endpoint) = try_cached_endpoint(host, &cfg, ttl).await
    {
        return encode(&endpoint);
    }
    let session_id = (!req.session_id.trim().is_empty()).then_some(req.session_id.as_str());
    report_status(host, &cfg, session_id, "Waking Boat.dev VM...").await;
    let res = provision_and_expose(host, &cfg, ttl, session_id, req.force_refresh).await;
    let _ = register_host(host, &cfg).await;
    let _ = emit_updated(host).await;
    res
}

async fn peek_endpoint<H: Host>(host: &H) -> Result<Value, HostError> {
    let Ok(cfg) = require_config(host).await else {
        return Ok(Value::Null);
    };
    let Some(endpoint) = try_cached_endpoint(host, &cfg, 60).await else {
        return Ok(Value::Null);
    };
    encode(&endpoint)
}

async fn try_cached_endpoint<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    ttl: u64,
) -> Option<AcpHostEndpoint> {
    let state = store::get::<BoatAcpVmState, _>(host, NAMESPACE, STATE_KEY)
        .await
        .ok()
        .flatten()?;
    if state.sandbox_id.trim().is_empty() {
        return None;
    }
    let url = state.endpoint_url.as_deref()?.trim();
    if url.is_empty() {
        return None;
    }
    let now = now_epoch_ms();
    let hot_window_ms = ((ttl * 1000) / 2).clamp(20_000, 45_000);
    if state.verified_at_ms > 0 && now.saturating_sub(state.verified_at_ms) < hot_window_ms {
        return Some(build_endpoint(cfg, url.to_owned()));
    }
    if probe_cached_url(host, cfg, url).await {
        let extend_path = format!("/sandboxes/{}/extend", state.sandbox_id);
        let _ = boat_json(host, cfg, "POST", &extend_path, Some(json!({ "ttlSeconds": ttl }))).await;
        let updated = BoatAcpVmState {
            sandbox_id: state.sandbox_id,
            endpoint_url: Some(url.to_owned()),
            verified_at_ms: now,
        };
        let _ = store::put(host, NAMESPACE, STATE_KEY, &updated).await;
        return Some(build_endpoint(cfg, url.to_owned()));
    }
    None
}

async fn probe_cached_url<H: Host>(host: &H, cfg: &BoatAcpConfig, base_url: &str) -> bool {
    let url = format!("{}/health", base_url.trim_end_matches('/'));
    let mut headers = BTreeMap::new();
    if !cfg.proxy_token.trim().is_empty() {
        headers.insert(
            "authorization".to_owned(),
            format!("Bearer {}", cfg.proxy_token.trim()),
        );
    }
    let req = HttpRequest {
        method: "GET".to_owned(),
        url,
        headers,
        body: None,
        timeout_ms: Some(4_000),
    };
    let Ok(resp) = call_json::<_, _, HttpResponse>(host, services::HTTP, "request", &req).await
    else {
        return false;
    };
    if resp.status != 200 {
        return false;
    }
    serde_json::from_str::<Value>(&resp.body)
        .ok()
        .and_then(|v| v.get("proxy_api").and_then(Value::as_u64))
        .is_some_and(|api| api >= u64::from(provision::MIN_PROXY_API))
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

async fn provision_and_expose<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    ttl: u64,
    session_id: Option<&str>,
    force_restart: bool,
) -> Result<Value, HostError> {
    let sandbox_id = ensure_vm_running(host, cfg, ttl).await?;
    let opts = provision::EnsureProxyOpts {
        sandbox_id: &sandbox_id,
        idle_secs: ttl,
        session_id,
        force_restart,
    };
    ensure_proxy_with_recovery(host, cfg, &opts).await?;
    report_status(host, cfg, session_id, "Connecting to Boat.dev...").await;
    let hosted_url = expose_proxy_port(host, cfg, &sandbox_id).await?;
    let cached = BoatAcpVmState {
        sandbox_id,
        endpoint_url: Some(hosted_url.clone()),
        verified_at_ms: now_epoch_ms(),
    };
    let _ = store::put(host, NAMESPACE, STATE_KEY, &cached).await;
    encode(&build_endpoint(cfg, hosted_url))
}

async fn ensure_proxy_with_recovery<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    opts: &provision::EnsureProxyOpts<'_>,
) -> Result<(), HostError> {
    match provision::ensure_proxy_ready(host, cfg, opts).await {
        Ok(()) => Ok(()),
        Err(err) if err.code == "boat_sandbox_unresponsive" => {
            report_status(
                host,
                cfg,
                opts.session_id,
                "Restarting unresponsive Boat.dev VM...",
            )
            .await;
            restart_sandbox(host, cfg, opts.sandbox_id, opts.idle_secs).await?;
            provision::ensure_proxy_ready(host, cfg, opts).await
        }
        Err(err) => Err(err),
    }
}

async fn restart_sandbox<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    sandbox_id: &str,
    ttl_seconds: u64,
) -> Result<(), HostError> {
    let stop_path = format!("/sandboxes/{sandbox_id}/stop");
    let _ = boat_json(host, cfg, "POST", &stop_path, Some(json!({}))).await;
    let resume_path = format!("/sandboxes/{sandbox_id}/resume");
    let body = json!({ "type": cfg.machine_type, "ttlSeconds": ttl_seconds });
    let _ = boat_json(host, cfg, "POST", &resume_path, Some(body)).await?;
    Ok(())
}

pub(crate) async fn report_status<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    session_id: Option<&str>,
    detail: &str,
) {
    let _ = register_host_with_detail(host, cfg, Some(detail.to_owned())).await;
    if let Some(sid) = session_id.filter(|s| !s.trim().is_empty())
        && is_session_running(host, sid).await
    {
        let status = json!({
            "running": true,
            "external": true,
            "step": 0,
            "detail": detail,
        });
        let _ = store::put(host, "loop_status", sid, &status).await;
    }
    let _ = emit_updated(host).await;
}

async fn is_session_running<H: Host>(host: &H, session_id: &str) -> bool {
    store::get::<Value, _>(host, "loop_status", session_id)
        .await
        .ok()
        .flatten()
        .and_then(|v| v.get("running").and_then(Value::as_bool))
        == Some(true)
}

async fn ensure_proxy_token<H: Host>(
    host: &H,
    cfg: &mut BoatAcpConfig,
) -> Result<(), HostError> {
    if !cfg.proxy_token.trim().is_empty() {
        return Ok(());
    }
    let token = generate_proxy_token()?;
    let mut stored = store::get::<BoatAcpConfig, _>(host, NAMESPACE, CONFIG_KEY)
        .await?
        .unwrap_or_default();
    stored.proxy_token = token.clone();
    store::put(host, NAMESPACE, CONFIG_KEY, &stored).await?;
    cfg.proxy_token = token;
    Ok(())
}

async fn ensure_vm_running<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    ttl_seconds: u64,
) -> Result<String, HostError> {
    if let Some(state) = store::get::<BoatAcpVmState, _>(host, NAMESPACE, STATE_KEY).await?
        && !state.sandbox_id.is_empty()
        && let Some(sand) = get_sandbox(host, cfg, &state.sandbox_id).await?
    {
        wake_or_extend(host, cfg, &state.sandbox_id, &sand, ttl_seconds).await?;
        return Ok(state.sandbox_id);
    }
    if let Some((existing_id, existing_state)) = find_existing_acp_sandbox(host, cfg).await {
        store::put(
            host,
            NAMESPACE,
            STATE_KEY,
            &BoatAcpVmState {
                sandbox_id: existing_id.clone(),
                endpoint_url: None,
                verified_at_ms: 0,
            },
        )
        .await?;
        wake_or_extend(host, cfg, &existing_id, &existing_state, ttl_seconds).await?;
        return Ok(existing_id);
    }
    create_acp_sandbox(host, cfg, ttl_seconds).await
}

async fn wake_or_extend<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    sandbox_id: &str,
    state: &str,
    ttl_seconds: u64,
) -> Result<(), HostError> {
    if matches!(state, "stopped" | "archived") {
        let body = json!({ "type": cfg.machine_type, "ttlSeconds": ttl_seconds });
        let path = format!("/sandboxes/{sandbox_id}/resume");
        let _ = boat_json(host, cfg, "POST", &path, Some(body)).await?;
    } else {
        let path = format!("/sandboxes/{sandbox_id}/extend");
        let _ = boat_json(host, cfg, "POST", &path, Some(json!({ "ttlSeconds": ttl_seconds }))).await;
    }
    Ok(())
}

const ACP_SANDBOX_NAME: &str = "Nacho ACP Proxy";

async fn create_acp_sandbox<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    ttl_seconds: u64,
) -> Result<String, HostError> {
    let mut body = json!({
        "name": ACP_SANDBOX_NAME,
        "type": cfg.machine_type,
        "ttlSeconds": ttl_seconds,
        "labels": { "nacho_managed": "true", "nacho_acp_proxy": "true" }
    });
    if let Some(snap) = cfg.snapshot_name.as_deref().filter(|s| !s.trim().is_empty())
        && let Some(obj) = body.as_object_mut()
    {
        obj.insert("from".to_owned(), Value::String(snap.trim().to_owned()));
    }
    let created = boat_json(host, cfg, "POST", "/sandboxes", Some(body)).await?;
    let id = created
        .get("sandbox")
        .and_then(|s| s.get("id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| HostError::new("boat_acp", "Boat create did not return sandbox.id"))?
        .to_owned();
    store::put(
        host,
        NAMESPACE,
        STATE_KEY,
        &BoatAcpVmState {
            sandbox_id: id.clone(),
            endpoint_url: None,
            verified_at_ms: 0,
        },
    )
    .await?;
    Ok(id)
}

async fn find_existing_acp_sandbox<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
) -> Option<(String, String)> {
    let resp = send_boat(host, cfg, "GET", "/sandboxes", None).await.ok()?;
    if resp.status >= 400 {
        return None;
    }
    let val: Value = serde_json::from_str(&resp.body).ok()?;
    let list = val.get("sandboxes").and_then(Value::as_array)?;
    pick_acp_sandbox(list)
}

fn is_acp_proxy_sandbox(item: &Value) -> bool {
    let by_label = item
        .get("labels")
        .and_then(|l| l.get("nacho_acp_proxy"))
        .and_then(Value::as_str)
        == Some("true");
    let by_name = item
        .get("name")
        .and_then(Value::as_str)
        .is_some_and(|n| {
            n.eq_ignore_ascii_case(ACP_SANDBOX_NAME) || n.eq_ignore_ascii_case("nacho-acp-proxy")
        });
    by_label || by_name
}

fn pick_acp_sandbox(sandboxes: &[Value]) -> Option<(String, String)> {
    let mut fallback: Option<(String, String)> = None;
    for item in sandboxes {
        if !is_acp_proxy_sandbox(item) {
            continue;
        }
        let Some(id) = item.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            continue;
        };
        let state = item
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("stopped");
        if matches!(state, "deleted" | "destroyed" | "deleting" | "error") {
            continue;
        }
        if matches!(state, "ready" | "running" | "starting") {
            return Some((id.to_owned(), state.to_owned()));
        }
        if fallback.is_none() {
            fallback = Some((id.to_owned(), state.to_owned()));
        }
    }
    fallback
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
    if let Some(state) = store::get::<BoatAcpVmState, _>(host, NAMESPACE, STATE_KEY).await?
        && !state.sandbox_id.is_empty()
    {
        let path = format!("/sandboxes/{}/stop", state.sandbox_id);
        let _ = boat_json(host, &cfg, "POST", &path, Some(json!({}))).await;
        let cleared = BoatAcpVmState {
            sandbox_id: state.sandbox_id,
            endpoint_url: None,
            verified_at_ms: 0,
        };
        let _ = store::put(host, NAMESPACE, STATE_KEY, &cleared).await;
    }
    Ok(Value::Null)
}

async fn get_sandbox<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    sandbox_id: &str,
) -> Result<Option<String>, HostError> {
    let path = format!("/sandboxes/{sandbox_id}");
    let resp = send_boat(host, cfg, "GET", &path, None).await?;
    if resp.status == 404 {
        return Ok(None);
    }
    if resp.status >= 400 {
        return Err(format_boat_http_error(resp.status, &resp.body));
    }
    let val: Value = serde_json::from_str(&resp.body)
        .map_err(|err| HostError::new("boat_decode", err.to_string()))?;
    Ok(val
        .get("sandbox")
        .and_then(|s| s.get("state"))
        .and_then(Value::as_str)
        .map(str::to_owned))
}

const DEFAULT_BOAT_API_TIMEOUT_MS: u64 = 30_000;

pub(crate) struct BoatHttpReq<'a> {
    pub method: &'a str,
    pub path: &'a str,
    pub body: Option<Value>,
    pub timeout_ms: u64,
}

pub(crate) async fn boat_json<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> Result<Value, HostError> {
    boat_json_with(
        host,
        cfg,
        BoatHttpReq {
            method,
            path,
            body,
            timeout_ms: DEFAULT_BOAT_API_TIMEOUT_MS,
        },
    )
    .await
}

pub(crate) async fn boat_json_with<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    spec: BoatHttpReq<'_>,
) -> Result<Value, HostError> {
    let resp = send_boat_with(host, cfg, spec).await?;
    if resp.status >= 400 {
        return Err(format_boat_http_error(resp.status, &resp.body));
    }
    serde_json::from_str(&resp.body)
        .map_err(|err| HostError::new("boat_decode", err.to_string()))
}

pub(crate) fn format_boat_http_error(status: u16, body: &str) -> HostError {
    if let Ok(val) = serde_json::from_str::<Value>(body) {
        let api_code = val.get("code").and_then(Value::as_str).unwrap_or_default();
        let err_code = if status == 504 || api_code == "sandbox_unresponsive" {
            "boat_sandbox_unresponsive"
        } else {
            "boat_acp_http"
        };
        if let Some(msg) = val
            .get("message")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return HostError::new(err_code, format!("Boat.dev ({status}): {msg}"));
        }
    }
    let err_code = if status == 504 {
        "boat_sandbox_unresponsive"
    } else {
        "boat_acp_http"
    };
    let snippet: String = body.trim().chars().take(200).collect();
    if snippet.is_empty() {
        HostError::new(err_code, format!("Boat.dev returned HTTP {status}"))
    } else {
        HostError::new(err_code, format!("Boat.dev ({status}): {snippet}"))
    }
}

async fn send_boat<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> Result<HttpResponse, HostError> {
    send_boat_with(
        host,
        cfg,
        BoatHttpReq {
            method,
            path,
            body,
            timeout_ms: DEFAULT_BOAT_API_TIMEOUT_MS,
        },
    )
    .await
}

async fn send_boat_with<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    spec: BoatHttpReq<'_>,
) -> Result<HttpResponse, HostError> {
    let url = format!("{}{}", cfg.api_base.trim_end_matches('/'), spec.path);
    let mut headers = BTreeMap::new();
    headers.insert(
        "authorization".to_owned(),
        format!("Bearer {}", cfg.api_key.trim()),
    );
    headers.insert("accept".to_owned(), "application/json".to_owned());
    let body_str = match spec.body {
        Some(v) => {
            headers.insert("content-type".to_owned(), "application/json".to_owned());
            Some(
                serde_json::to_string(&v)
                    .map_err(|err| HostError::new("serialize", err.to_string()))?,
            )
        }
        None => None,
    };
    let req = HttpRequest {
        method: spec.method.to_owned(),
        url,
        headers,
        body: body_str,
        timeout_ms: Some(spec.timeout_ms),
    };
    call_json(host, services::HTTP, "request", &req).await
}

async fn load_effective_config<H: Host>(host: &H) -> Result<BoatAcpConfig, HostError> {
    let mut cfg = store::get::<BoatAcpConfig, _>(host, NAMESPACE, CONFIG_KEY)
        .await?
        .unwrap_or_default();
    if cfg.api_key.trim().is_empty()
        && let Ok(val) = host
            .call(BOAT_SANDBOX_SERVICE, "export_config", Value::Null)
            .await
        && let Ok(shared) = serde_json::from_value::<SharedBoatCfg>(val)
        && !shared.api_key.trim().is_empty()
    {
        cfg.api_key = shared.api_key;
        if let Some(base) = shared.api_base {
            cfg.api_base = base;
        }
    }
    Ok(cfg)
}

async fn require_config<H: Host>(host: &H) -> Result<BoatAcpConfig, HostError> {
    let cfg = load_effective_config(host).await?;
    if cfg.api_key.trim().is_empty() {
        return Err(HostError::new(
            "boat_acp_unconfigured",
            "Configure BOAT_API_KEY in Settings -> Sandboxes or ACP Agents first.",
        ));
    }
    Ok(cfg)
}

async fn register_host<H: Host>(host: &H, cfg: &BoatAcpConfig) -> Result<(), HostError> {
    register_host_with_detail(host, cfg, None).await
}

async fn register_host_with_detail<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    detail_override: Option<String>,
) -> Result<(), HostError> {
    let ready = !cfg.api_key.trim().is_empty();
    let desc = AcpHostDescriptor {
        id: HOST_ID.to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        label: "Boat.dev".to_owned(),
        icon: ICON_SVG.to_owned(),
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
            Some(if ready {
                format!("Ready · Boat {} VM (auto-reuses Boat sandbox key)", cfg.machine_type)
            } else {
                "Configure Boat API key here or in Settings -> Sandboxes".to_owned()
            })
        }),
        config_fields: boat_config_fields(cfg),
        actions: vec![AcpActionButton {
            id: "sleep-boat-acp".to_owned(),
            label: "Stop ACP VM".to_owned(),
            action: "sleep_now".to_owned(),
            icon: Some("moon".to_owned()),
            payload: None,
        }],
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
            key: "proxy_channel".to_owned(),
            label: "Runtime Channel".to_owned(),
            placeholder: "auto, release, or dev".to_owned(),
            action: "set_field".to_owned(),
            secret: false,
            current_value: cfg.proxy_channel.clone(),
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
    host.emit(
        topics::UI_UPDATED,
        json!({ "kind": "acp_remote", "host_id": HOST_ID }),
    )
    .await
}

pub(crate) fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn generate_proxy_token() -> Result<String, HostError> {
    let bytes = random_bytes_32()
        .ok_or_else(|| HostError::new("boat_acp_rng", "failed generating proxy token"))?;
    let mut out = String::with_capacity(5 + 64);
    out.push_str("nacp_");
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    Ok(out)
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn random_bytes_32() -> Option<[u8; 32]> {
    let mut buf = [0_u8; 32];
    getrandom::fill(&mut buf).ok()?;
    Some(buf)
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn random_bytes_32() -> Option<[u8; 32]> {
    use js_sys::{Array, Function, Reflect, Uint8Array};
    use wasm_bindgen::{JsCast, JsValue};

    let global = js_sys::global();
    let crypto = Reflect::get(&global, &JsValue::from_str("crypto")).ok()?;
    let func = Reflect::get(&crypto, &JsValue::from_str("getRandomValues"))
        .ok()?
        .dyn_into::<Function>()
        .ok()?;
    let arr = Uint8Array::new_with_length(32);
    let _ = func.apply(&crypto, &Array::of1(&arr)).ok()?;
    let mut buf = [0_u8; 32];
    arr.copy_to(&mut buf);
    Some(buf)
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn now_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn now_epoch_ms() -> u64 {
    js_sys::Date::now() as u64
}

fn unknown(service: &str, method: &str) -> HostError {
    HostError::new(
        "unknown_method",
        format!("unsupported call {service}.{method}"),
    )
}
