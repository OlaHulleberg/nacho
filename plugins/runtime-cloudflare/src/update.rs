use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::runtime::RuntimeReadiness;
use nacho_contracts::services;
use nacho_contracts::ui::UiActionRes;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::{
    self, CloudflareConfig, auth_headers, emit_updated, load_config, register_ready_inventory,
    set_loop_phase, set_setup_phase,
};
use crate::host::{Host, HostError, call_json};
use crate::inventory;
use crate::manifest::{CONFIG_KEY, INVENTORY_KEY, NAMESPACE};
use crate::provision::{self, REQUIRED_WORKER_API};
use crate::store;

#[derive(Debug, Deserialize)]
struct HealthRes {
    #[serde(default)]
    worker_api: u32,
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
        let _ = persist_ready(host, &config, None).await;
        return config;
    }
    if let Some(sid) = session_id {
        set_loop_phase(host, sid, "Updating Cloud worker...").await;
    }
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
    let _ = emit_updated(host).await;
}
