use nacho_contracts::managed_updates::ListManagedUpdatesRes;
use nacho_contracts::storage::{KvComparePutReq, KvListReq, KvListRes, KvPutReq};
use nacho_contracts::timer::ScheduleTimerReq;
use nacho_contracts::{services, topics};
use serde_json::{Value, json};

use crate::api::{CloudflareConfig, load_config, post_json};
use crate::host::{Host, HostError, call_json, call_void};
use crate::manifest::{ID, NAMESPACE};
use crate::{release, store};

pub(crate) const REFRESH: &str = "runtime_cloudflare.refresh_update_list";
const CACHE_MS: i64 = 30_000;

fn key(service: &str) -> String {
    format!("update_list:{service}")
}

fn scope(cfg: &CloudflareConfig) -> Value {
    json!([cfg.worker_url, cfg.account_id, cfg.channel])
}

pub(super) async fn route<H: Host>(
    host: &H,
    cfg: &CloudflareConfig,
    input: &Value,
) -> Result<Option<Value>, HostError> {
    let Some(service) = input["service"]
        .as_str()
        .filter(|s| s.starts_with(services::UPDATE_PROVIDER_PREFIX))
    else {
        return Ok(None);
    };
    if matches!(
        input["method"].as_str(),
        Some("set_policy" | "force_pause_update" | "cancel_update")
    ) {
        return forward_update_call(host, cfg, service, input)
            .await
            .map(Some);
    }
    if input["method"] != "list" {
        mark_stale(host, cfg, service).await;
    } else if input["input"]["cached_only"] == true {
        return cached(host, cfg, service).await.map(Some);
    } else if input["input"]["sidebar_only"] != true {
        let base = cfg.worker_url.trim_end_matches('/');
        let result = crate::pool::manage_read(host, cfg, base, input.clone()).await?;
        if let Some(items) = result.as_array() {
            let cache = json!({"at":release::now_ms(),"scope":scope(cfg),"items":items});
            let _ = store::put(host, NAMESPACE, &key(service), &cache).await;
        }
        return Ok(Some(result));
    }
    Ok(None)
}

pub(crate) async fn forward_update_call<H: Host>(
    host: &H,
    cfg: &CloudflareConfig,
    service: &str,
    input: &Value,
) -> Result<Value, HostError> {
    let base = cfg.worker_url.trim_end_matches('/');
    let result = crate::pool::manage_read(host, cfg, base, input.clone()).await?;
    if matches!(
        input["method"].as_str(),
        Some("set_policy" | "force_pause_update" | "cancel_update")
    ) {
        mark_stale(host, cfg, service).await;
    }
    Ok(result)
}

pub(crate) async fn mark_all_stale<H: Host>(host: &H) {
    let request = KvListReq {
        namespace: NAMESPACE.into(),
        prefix: "update_list:".into(),
    };
    let Ok(list) =
        call_json::<_, _, KvListRes>(host, services::STORAGE, "kv_list", &request).await
    else {
        return;
    };
    for entry in list.entries {
        mark_entry_stale(host, entry.key, entry.value).await;
    }
}

async fn mark_entry_stale<H: Host>(host: &H, key: String, value: Value) {
    if value["at"].is_null() {
        return;
    }
    let mut stale = value.clone();
    stale["at"] = Value::Null;
    let request = KvComparePutReq {
        expected: Some(value),
        write: KvPutReq {
            namespace: NAMESPACE.into(),
            key,
            value: stale,
        },
    };
    let _ = call_void(host, services::STORAGE, "kv_compare_put", &request).await;
}

async fn mark_stale<H: Host>(host: &H, cfg: &CloudflareConfig, service: &str) {
    let key = key(service);
    let Ok(Some(saved)) = store::get::<Value, _>(host, NAMESPACE, &key).await else {
        return;
    };
    if saved["scope"] != scope(cfg) || saved["at"].is_null() {
        return;
    }
    let mut stale = saved.clone();
    stale["at"] = Value::Null;
    let request = KvComparePutReq {
        expected: Some(saved),
        write: KvPutReq {
            namespace: NAMESPACE.into(),
            key,
            value: stale,
        },
    };
    let _ = call_void(host, services::STORAGE, "kv_compare_put", &request).await;
}

async fn cached<H: Host>(
    host: &H,
    cfg: &CloudflareConfig,
    service: &str,
) -> Result<Value, HostError> {
    let cached = store::get::<Value, _>(host, NAMESPACE, &key(service))
        .await?
        .filter(|value| value["scope"] == scope(cfg))
        .unwrap_or_default();
    if !cached["at"]
        .as_i64()
        .is_some_and(|at| (0..CACHE_MS).contains(&(release::now_ms() - at)))
    {
        let request = ScheduleTimerReq {
            timer_id: Some(format!("{REFRESH}:{service}")),
            delay_ms: 10,
            topic: REFRESH.into(),
            payload: json!({"service":service, "scope":scope(cfg)}),
            owner_plugin_id: ID.into(),
        };
        let _ = call_void(host, services::TIMER, "schedule", &request).await;
    }
    Ok(cached.get("items").cloned().unwrap_or_else(|| json!([])))
}

pub(crate) async fn refresh<H: Host>(host: &H, event: Value) -> Result<(), HostError> {
    let Some(service) = event["service"]
        .as_str()
        .filter(|s| s.starts_with(services::UPDATE_PROVIDER_PREFIX))
    else {
        return Ok(());
    };
    let cfg = load_config(host).await?;
    if event["scope"] != scope(&cfg) || !cfg.managed_pool() {
        return Ok(());
    }
    let url = format!("{}/pool/manage", cfg.worker_url.trim_end_matches('/'));
    let request = json!({"service":service, "method":"list", "input":{"sidebar_only":false}});
    let Ok(items) = post_json::<_, _, ListManagedUpdatesRes>(host, &cfg, &url, &request).await
    else {
        return Ok(());
    };
    let cache = json!({"at":release::now_ms(),"scope":scope(&cfg),"items":items});
    store::put(host, NAMESPACE, &key(service), &cache).await?;
    let _ = host.emit(topics::UPDATES_CHANGED, Value::Null).await;
    Ok(())
}
