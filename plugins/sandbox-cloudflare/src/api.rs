use nacho_contracts::runtime::{ComputeStatus, ListRuntimesRes, RuntimeReadiness};
use nacho_contracts::sandbox::{
    RegisterSandboxReq, SandboxActionButton, SandboxBudgetPolicy, SandboxExecReq, SandboxExecRes,
    SandboxProbeRes, SandboxProvider, SandboxRateCard, SandboxReadiness, SandboxSessionReq,
    SandboxUsageDelta,
};
use nacho_contracts::services;
use nacho_contracts::topics;
use nacho_contracts::ui::{UiActionReq, UiActionRes};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void, decode, encode};
use crate::manifest::{
    BACKEND_SERVICE, CONFIG_KEY, DEFAULT_PRESET, ID, NAMESPACE, PROVIDER_ID, SERVICE,
};
use crate::store;

const CF_INCLUDED_VCPU_SECS: u64 = 22_500;
const CF_INCLUDED_GIB_SECS: u64 = 90_000;
const CF_INCLUDED_DISK_GB_SECS: u64 = 720_000;
const CF_VCPU_MICROCENTS: u64 = 2_000;
const CF_GIB_MICROCENTS: u64 = 250;
const CF_DISK_MICROCENTS: u64 = 7;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CfSandboxConfig {
    #[serde(default = "default_preset")]
    pub preset: String,
}

impl Default for CfSandboxConfig {
    fn default() -> Self {
        Self {
            preset: default_preset(),
        }
    }
}

fn default_preset() -> String {
    DEFAULT_PRESET.to_owned()
}

#[derive(Debug, Deserialize)]
struct BackendAvailRes {
    #[serde(default)]
    available: bool,
    #[serde(default)]
    detail: Option<String>,
}

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    let cfg = load_config(host).await?;
    register_provider(host, &cfg).await
}

#[cfg(feature = "native")]
pub(crate) async fn unmount<H: Host>(host: &H) -> Result<(), HostError> {
    let req = nacho_contracts::sandbox::UnregisterSandboxReq {
        id: PROVIDER_ID.to_owned(),
    };
    let _ = call_void(host, services::SANDBOXES, "unregister", &req).await;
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
        "exec" => exec(host, decode(input)?).await,
        "status" => status(host, decode(input)?).await,
        "sleep" => sleep(host, decode(input)?).await,
        "changes" => changes(host, decode(input)?).await,
        "probe_usage" => probe_usage(host).await,
        "export_config" => export_config(host).await,
        "import_config" => import_config(host, input).await,
        "ui_action" => ui_action(host, decode(input)?).await,
        "set_preset" => encode(&action_set_preset(host, &input).await?),
        _ => Err(unknown(SERVICE, method)),
    }
}

async fn ui_action<H: Host>(host: &H, req: UiActionReq) -> Result<Value, HostError> {
    let res = match req.action_id.as_str() {
        "set_preset" => action_set_preset(host, &req.payload).await?,
        other => UiActionRes {
            ok: false,
            message: Some(format!("unsupported Cloudflare sandbox action: {other}")),
            data: Value::Null,
        },
    };
    encode(&res)
}

async fn action_set_preset<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let preset = payload
        .get("preset")
        .and_then(Value::as_str)
        .unwrap_or(DEFAULT_PRESET);
    if !matches!(preset, "standard" | "lite" | "basic") {
        return Ok(UiActionRes {
            ok: false,
            message: Some(format!("Unsupported container preset: {preset}")),
            data: Value::Null,
        });
    }
    let cfg = CfSandboxConfig {
        preset: preset.to_owned(),
    };
    store::put(host, NAMESPACE, CONFIG_KEY, &cfg).await?;
    register_provider(host, &cfg).await?;
    emit_updated(host).await?;
    Ok(UiActionRes {
        ok: true,
        message: Some(format!("Cloudflare container preset set to {preset}")),
        data: json!({ "preset": preset }),
    })
}

async fn export_config<H: Host>(host: &H) -> Result<Value, HostError> {
    let cfg = load_config(host).await?;
    encode(&cfg)
}

async fn import_config<H: Host>(host: &H, input: Value) -> Result<Value, HostError> {
    if input.is_null() {
        return Ok(Value::Null);
    }
    let cfg: CfSandboxConfig = decode(input)?;
    store::put(host, NAMESPACE, CONFIG_KEY, &cfg).await?;
    register_provider(host, &cfg).await?;
    Ok(Value::Null)
}

async fn exec<H: Host>(host: &H, req: SandboxExecReq) -> Result<Value, HostError> {
    let cfg = load_config(host).await?;
    let mut res: SandboxExecRes = match call_json(host, BACKEND_SERVICE, "exec", &req).await {
        Ok(res) => res,
        Err(err) if err.code == "service_not_found" => {
            return Err(HostError::new(
                "sandbox_unavailable",
                "Cloudflare container binding is not attached on this host.",
            ));
        }
        Err(err) => return Err(err),
    };
    res.provider_id = PROVIDER_ID.to_owned();
    if res.usage.vcpu_seconds == 0 && res.usage.gib_seconds == 0 {
        res.usage = estimate_delta(&cfg, res.usage.active_seconds.max(1));
    }
    encode(&res)
}

async fn status<H: Host>(host: &H, req: SandboxSessionReq) -> Result<Value, HostError> {
    match host.call(BACKEND_SERVICE, "status", encode(&req)?).await {
        Ok(val) => Ok(val),
        Err(_) => encode(&ComputeStatus::default()),
    }
}

async fn sleep<H: Host>(host: &H, req: SandboxSessionReq) -> Result<Value, HostError> {
    match host.call(BACKEND_SERVICE, "sleep", encode(&req)?).await {
        Ok(val) => Ok(val),
        Err(_) => encode(&ComputeStatus::default()),
    }
}

async fn changes<H: Host>(host: &H, req: SandboxSessionReq) -> Result<Value, HostError> {
    match host.call(BACKEND_SERVICE, "changes", encode(&req)?).await {
        Ok(val) => Ok(val),
        Err(_) => Ok(Value::Null),
    }
}

async fn probe_usage<H: Host>(host: &H) -> Result<Value, HostError> {
    let cfg = load_config(host).await?;
    let _ = register_provider(host, &cfg).await;
    if let Ok(avail) =
        call_json::<_, _, BackendAvailRes>(host, BACKEND_SERVICE, "is_available", &Value::Null)
            .await
    {
        return encode(&SandboxProbeRes {
            active_instances: u32::from(avail.available),
            can_start: Some(avail.available),
            note: avail.detail.or_else(|| {
                Some(if avail.available {
                    "Cloudflare Container binding attached (tracked per-command against $5 Workers Paid included quota)".to_owned()
                } else {
                    "Worker deployed in isolate-only mode (no [[containers]] binding)".to_owned()
                })
            }),
            ..SandboxProbeRes::default()
        });
    }
    let active = probe_local_cf_inventory(host).await;
    encode(&SandboxProbeRes {
        active_instances: active.unwrap_or(0),
        can_start: Some(active.is_some()),
        note: Some(match active {
            Some(n) => format!(
                "Cloudflare runtime connected ({n} active container instance(s)); $5 Workers Paid includes 375 vCPU-min, 25 GiB-hr, 200 GB-hr/mo"
            ),
            None => "Connect Cloudflare in Settings -> Runtimes to enable Cloudflare Containers".to_owned(),
        }),
        ..SandboxProbeRes::default()
    })
}

async fn probe_local_cf_inventory<H: Host>(host: &H) -> Option<u32> {
    let runtimes: ListRuntimesRes = call_json(host, services::RUNTIMES, "list", &Value::Null)
        .await
        .ok()?;
    let target = runtimes.runtimes.iter().find(|r| r.id == PROVIDER_ID)?;
    if target.readiness != RuntimeReadiness::Ready {
        return None;
    }
    Some(
        target
            .inventory
            .as_ref()
            .map_or(0, |inv| inv.active_instances),
    )
}

async fn detect_readiness<H: Host>(host: &H) -> (SandboxReadiness, String) {
    if let Ok(avail) =
        call_json::<_, _, BackendAvailRes>(host, BACKEND_SERVICE, "is_available", &Value::Null)
            .await
    {
        return if avail.available {
            (
                SandboxReadiness::Ready,
                avail
                    .detail
                    .unwrap_or_else(|| "Cloudflare Container binding ready".to_owned()),
            )
        } else {
            (
                SandboxReadiness::NeedsAuth,
                avail.detail.unwrap_or_else(|| {
                    "Isolate-only Worker (deploy with [[containers]] to enable)".to_owned()
                }),
            )
        };
    }
    match probe_local_cf_inventory(host).await {
        Some(active) => (
            SandboxReadiness::Ready,
            format!("Connected via Cloudflare runtime ({active} active)"),
        ),
        None => (
            SandboxReadiness::NeedsAuth,
            "Connect Cloudflare in Settings -> Runtimes".to_owned(),
        ),
    }
}

async fn register_provider<H: Host>(host: &H, cfg: &CfSandboxConfig) -> Result<(), HostError> {
    let (spec, rate_card) = preset_spec(&cfg.preset);
    let (readiness, detail) = detect_readiness(host).await;
    let provider = SandboxProvider {
        id: PROVIDER_ID.to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        label: "Cloudflare".to_owned(),
        icon: "cloud".to_owned(),
        description: "Containers · sandboxes only".to_owned(),
        connection_id: Some("cloudflare".to_owned()),
        priority: 90,
        readiness,
        status_detail: Some(detail),
        instance_spec: Some(spec.to_owned()),
        supports_usage_probe: true,
        default_budget: default_cf_budget(),
        rate_card,
        config_fields: Vec::new(),
        actions: preset_actions(&cfg.preset),
    };
    let req = RegisterSandboxReq { provider };
    let _ = call_void(host, services::SANDBOXES, "register", &req).await;
    Ok(())
}

fn default_cf_budget() -> SandboxBudgetPolicy {
    SandboxBudgetPolicy {
        enabled: true,
        allow_overage: false,
        weight: 100,
        safety_margin_pct: 90,
        max_overage_cents: None,
        max_concurrent: Some(10),
        included_vm_seconds: None,
        included_credits_cents: None,
        included_vcpu_seconds: Some(CF_INCLUDED_VCPU_SECS),
        included_gib_seconds: Some(CF_INCLUDED_GIB_SECS),
        included_disk_gb_seconds: Some(CF_INCLUDED_DISK_GB_SECS),
        plan_label: Some("$5/mo CF Workers Paid".to_owned()),
    }
}

fn preset_actions(active: &str) -> Vec<SandboxActionButton> {
    vec![
        SandboxActionButton {
            id: "preset-standard".to_owned(),
            label: "2 vCPU / 8 GiB".to_owned(),
            action: "set_preset".to_owned(),
            icon: Some("cpu".to_owned()),
            payload: Some(json!({ "preset": "standard" })),
            group: Some("preset".to_owned()),
            selected: active == "standard" || active.is_empty(),
        },
        SandboxActionButton {
            id: "preset-lite".to_owned(),
            label: "1 vCPU / 4 GiB".to_owned(),
            action: "set_preset".to_owned(),
            icon: Some("cpu".to_owned()),
            payload: Some(json!({ "preset": "lite" })),
            group: Some("preset".to_owned()),
            selected: active == "lite",
        },
        SandboxActionButton {
            id: "preset-basic".to_owned(),
            label: "0.25 vCPU / 1 GiB".to_owned(),
            action: "set_preset".to_owned(),
            icon: Some("cpu".to_owned()),
            payload: Some(json!({ "preset": "basic" })),
            group: Some("preset".to_owned()),
            selected: active == "basic",
        },
    ]
}

pub(crate) fn preset_spec(preset: &str) -> (&'static str, SandboxRateCard) {
    match preset {
        "lite" => (
            "1 vCPU / 4 GiB / 8 GB",
            SandboxRateCard {
                vcpu: 1.0,
                memory_gib: 4.0,
                disk_gb: 8.0,
                per_vcpu_sec_microcents: CF_VCPU_MICROCENTS,
                per_gib_sec_microcents: CF_GIB_MICROCENTS,
                per_disk_gb_sec_microcents: CF_DISK_MICROCENTS,
                ..SandboxRateCard::default()
            },
        ),
        "basic" => (
            "0.25 vCPU / 1 GiB / 4 GB",
            SandboxRateCard {
                vcpu: 0.25,
                memory_gib: 1.0,
                disk_gb: 4.0,
                per_vcpu_sec_microcents: CF_VCPU_MICROCENTS,
                per_gib_sec_microcents: CF_GIB_MICROCENTS,
                per_disk_gb_sec_microcents: CF_DISK_MICROCENTS,
                ..SandboxRateCard::default()
            },
        ),
        _ => (
            "2 vCPU / 8 GiB / 20 GB",
            SandboxRateCard {
                vcpu: 2.0,
                memory_gib: 8.0,
                disk_gb: 20.0,
                per_vcpu_sec_microcents: CF_VCPU_MICROCENTS,
                per_gib_sec_microcents: CF_GIB_MICROCENTS,
                per_disk_gb_sec_microcents: CF_DISK_MICROCENTS,
                ..SandboxRateCard::default()
            },
        ),
    }
}

pub(crate) fn estimate_delta(cfg: &CfSandboxConfig, active_seconds: u64) -> SandboxUsageDelta {
    let (_, rate) = preset_spec(&cfg.preset);
    let secs = active_seconds.max(1);
    SandboxUsageDelta {
        active_seconds: secs,
        billed_vm_seconds: secs,
        vcpu_seconds: ((secs as f64) * rate.vcpu).round() as u64,
        gib_seconds: ((secs as f64) * rate.memory_gib).round() as u64,
        disk_gb_seconds: ((secs as f64) * rate.disk_gb).round() as u64,
        estimated_spend_cents: 0,
    }
}

async fn load_config<H: Host>(host: &H) -> Result<CfSandboxConfig, HostError> {
    Ok(store::get::<CfSandboxConfig, _>(host, NAMESPACE, CONFIG_KEY)
        .await?
        .unwrap_or_default())
}

async fn emit_updated<H: Host>(host: &H) -> Result<(), HostError> {
    host.emit(
        topics::UI_UPDATED,
        json!({ "kind": "sandboxes", "provider_id": PROVIDER_ID }),
    )
    .await
}

fn unknown(service: &str, method: &str) -> HostError {
    HostError::new(
        "unknown_method",
        format!("unsupported call {service}.{method}"),
    )
}
