use super::*;
use nacho_contracts::file_store::{
    DEFAULT_RETENTION_DAYS, OUTPUT_CHANGES, OutputChange, RETENTION_DAYS,
};
use nacho_contracts::storage::{KvListKeysRes, KvListPageRes};
use std::collections::BTreeSet;

pub(super) const DAY: u64 = 86_400_000;
pub(crate) const TICK: &str = "tools.output_expiry";
const DUE: &str = "tool_output_due";

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(super) fn now() -> u64 {
    js_sys::Date::now() as u64
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) fn now() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub(super) async fn days(host: &impl Host) -> Result<u64, HostError> {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    let value = host
        .call(services::EXEC, "output_retention", Value::Null)
        .await?;
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    let value = host
        .call(
            services::STORAGE,
            "kv_get",
            json!({
                "namespace":"ui_state","key":"studio"
            }),
        )
        .await?["value"]["attachment_retention_days"]
        .clone();
    Ok(value
        .as_u64()
        .filter(|n| RETENTION_DAYS.contains(n))
        .unwrap_or(DEFAULT_RETENTION_DAYS))
}

pub(super) fn check(metadata: &Value) -> Result<Option<u64>, HostError> {
    let expires: Option<u64> = decode(metadata["expires_at_ms"].clone())?;
    if expires.is_some_and(|ms| ms <= now()) || metadata["deleting"] == true {
        return Err(HostError::new(
            "file_expired",
            "Attachment has expired or been deleted",
        ));
    }
    Ok(expires)
}

async fn remove(host: &impl Host, ns: &str, key: &str) -> Result<(), HostError> {
    host.call(
        services::STORAGE,
        "kv_delete",
        json!({"namespace":ns,"key":key}),
    )
    .await?;
    Ok(())
}

async fn schedule(host: &impl Host, delay: u64) {
    let req = json!({"owner_plugin_id":crate::manifest::ID, "timer_id":TICK,
        "topic":TICK, "delay_ms":delay.clamp(100,DAY)});
    let _ = host.call(services::TIMER, "schedule", req).await;
}

async fn page(host: &impl Host, namespace: &str) -> Result<KvListPageRes, HostError> {
    let req = json!({"namespace":namespace,"limit":16});
    call_json(host, services::STORAGE, "kv_list_page", &req).await
}

fn due(expires: u64, key: &str) -> String {
    format!("{expires:020}:{key}")
}

pub(super) async fn track(host: &impl Host, key: &str, expires: u64) -> Result<(), HostError> {
    host.call(
        services::STORAGE,
        "kv_put",
        json!({
            "namespace":DUE,"key":due(expires,key),"value":expires
        }),
    )
    .await?;
    arm(host).await;
    Ok(())
}

pub(crate) async fn arm(host: &impl Host) {
    if let Ok(delay) = next_delay(host).await {
        if let Some(delay) = delay {
            schedule(host, delay).await;
        }
    } else {
        schedule(host, 60_000).await;
    }
}

async fn next_delay(host: &impl Host) -> Result<Option<u64>, HostError> {
    if !page(host, OUTPUT_CHANGES).await?.entries.is_empty() {
        return Ok(Some(100));
    }
    Ok(page(host, DUE)
        .await?
        .entries
        .first()
        .and_then(|row| row.value.as_u64())
        .map(|ms| ms.saturating_sub(now())))
}

pub(crate) async fn run(host: &impl Host) {
    if sweep(host).await.is_err() {
        schedule(host, 60_000).await;
    } else {
        arm(host).await;
    }
}

async fn sweep(host: &impl Host) -> Result<(), HostError> {
    let mut failed = false;
    for entry in page(host, DUE).await?.entries {
        let ms = entry.value.as_u64().ok_or_else(unavailable)?;
        if ms > now() {
            break;
        }
        let (_, key) = entry.key.split_once(':').ok_or_else(unavailable)?;
        if expire(host, key, ms).await.is_err() {
            failed = true;
        }
    }
    for entry in page(host, OUTPUT_CHANGES).await?.entries {
        change(host, decode(entry.value)?).await?;
        remove(host, OUTPUT_CHANGES, &entry.key).await?;
    }
    if failed {
        return Err(unavailable());
    }
    Ok(())
}

async fn expire(host: &impl Host, key: &str, ms: u64) -> Result<(), HostError> {
    let value = metadata(host, key).await?;
    if let Some(meta) = value
        && meta["expires_at_ms"] == ms
    {
        purge(host, key, &meta).await?;
    }
    remove(host, DUE, &due(ms, key)).await
}

async fn metadata(host: &impl Host, key: &str) -> Result<Option<Value>, HostError> {
    let req = KvGetReq {
        namespace: NAMESPACE.into(),
        key: key.into(),
    };
    let res: KvGetRes = call_json(host, services::STORAGE, "kv_get", &req).await?;
    Ok(res.value)
}

async fn purge(host: &impl Host, key: &str, meta: &Value) -> Result<(), HostError> {
    if !meta["object"].is_null() {
        call_void(host, services::EXEC, "discard_output", &meta["object"]).await?;
    } else {
        let size = meta["size_bytes"]
            .as_u64()
            .filter(|n| *n <= MAX_INLINE_OUTPUT_BYTES)
            .ok_or_else(unavailable)?;
        for index in 0..size.div_ceil(CHUNK as u64) {
            remove(host, NAMESPACE, &format!("{key}:{index}")).await?;
        }
    }
    remove(host, NAMESPACE, key).await?;
    Ok(())
}

async fn update(host: &impl Host, key: &str, req: &OutputChange) -> Result<(), HostError> {
    for _ in 0..8 {
        let Some(mut meta) = metadata(host, key).await? else {
            return Ok(());
        };
        let expected = meta.clone();
        let mut holders: BTreeSet<String> = if meta["holders"].is_null() {
            BTreeSet::from([req.session_id.clone()])
        } else {
            decode(meta["holders"].take())?
        };
        if meta["deleting"] != true {
            let changed = if req.release {
                holders.remove(&req.holder)
            } else {
                holders.insert(req.holder.clone())
            };
            if !changed {
                return Ok(());
            }
            meta["holders"] = encode(&holders)?;
            meta["deleting"] = json!(holders.is_empty());
            let cas = json!({"namespace":NAMESPACE,"key":key,"value":meta,"expected":expected});
            if host.call(services::STORAGE, "kv_compare_put", cas).await? != true {
                continue;
            }
        }
        if meta["deleting"] == true {
            purge(host, key, &meta).await?;
            if let Some(ms) = meta["expires_at_ms"].as_u64() {
                remove(host, DUE, &due(ms, key)).await?;
            }
        }
        return Ok(());
    }
    Err(unavailable())
}

fn valid_id(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(crate) async fn change(host: &impl Host, req: OutputChange) -> Result<(), HostError> {
    let prefix = format!("{}:", req.session_id);
    if req.holder != req.session_id {
        for id in &req.ids {
            if valid_id(id) {
                update(host, &format!("{prefix}{id}"), &req).await?;
            }
        }
        return Ok(());
    }
    if !req.release {
        return Err(unavailable());
    }
    let mut after = None;
    loop {
        let input = json!({"namespace":NAMESPACE,"prefix":prefix,"limit":128,"after":after});
        let page: KvListKeysRes =
            call_json(host, services::STORAGE, "kv_list_keys", &input).await?;
        for key in page.keys {
            if key.strip_prefix(&prefix).is_some_and(valid_id) {
                update(host, &key, &req).await?;
            }
        }
        after = page.next;
        if after.is_none() {
            return Ok(());
        }
    }
}
