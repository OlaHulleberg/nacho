use nacho_contracts::sandbox::ListSandboxesRes;
use nacho_contracts::services;
use nacho_contracts::timer::ScheduleTimerReq;
use serde_json::{Value, json};

use crate::api::emit_updated;
use crate::clock;
use crate::host::{Host, HostError, call_void, decode, encode};
use crate::manifest::{ID, NAMESPACE, REFRESH_CLOUD_LIST_TOPIC};
use crate::store;

const LIST_TTL_MS: u64 = 5_000;
const REFRESH_DELAY_MS: u64 = 10;

#[derive(serde::Deserialize, serde::Serialize)]
struct CachedList {
    fetched_ms: u64,
    result: Value,
}

fn is_forced(input: &Value) -> bool {
    input["force"] == true || input["refresh"] == true || input["force_refresh"] == true
}

fn cached_only(input: &Value) -> bool {
    input["cached_only"] == true && !is_forced(input)
}

impl CachedList {
    fn fresh(&self, input: &Value) -> bool {
        self.fetched_ms != 0
            && clock::current_now_ms(None)
                .checked_sub(self.fetched_ms)
                .is_some_and(|age| age < LIST_TTL_MS)
            && !is_forced(input)
    }
}

async fn cache_key<H: Host>(host: &H, runtime: &str) -> Result<String, HostError> {
    let targets = store::get::<Value, _>(host, "runtimes", "targets")
        .await?
        .unwrap_or_default();
    let target = &targets[runtime];
    let inventory = &target["inventory"];
    let scope = json!([
        runtime,
        target["service"],
        target["connection_id"],
        inventory["account"],
        inventory["endpoint"]
    ]);
    Ok(format!("cloud_list:{scope}"))
}

fn transient(error: &HostError) -> bool {
    match error.code.as_str() {
        "call_timeout" | "timeout" | "http_timeout" | "network" | "network_error" | "http" => true,
        "kernel" | "pool_management" => {
            let message = error.message.to_ascii_lowercase();
            [
                "timed out",
                "timeout",
                "error sending request",
                "connection reset",
                "connection refused",
                "network",
                "returned status 5",
                "returned status 408",
                "returned status 429",
            ]
            .iter()
            .any(|part| message.contains(part))
        }
        _ => false,
    }
}

pub(crate) async fn runtime<H: Host>(host: &H) -> Result<Option<String>, HostError> {
    Ok(store::get::<String, _>(host, "runtimes", "default")
        .await?
        .filter(|id| id != "local"))
}

pub(crate) async fn forward<H: Host>(
    host: &H,
    runtime: &str,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    let request = json!({"service":service,"method":method,"input":input});
    if method == "render_ui"
        || (method == "list" && (service != services::SANDBOXES || input["now_ms"].is_u64()))
    {
        return host
            .call(services::RUNTIMES, "pool_operation", request)
            .await;
    }
    let key = cache_key(host, runtime).await?;
    if method == "list" {
        return list(host, runtime, &key, request).await;
    }
    let result = host
        .call(services::RUNTIMES, "pool_operation", request)
        .await;
    if let Some(mut entry) = store::get::<CachedList, _>(host, NAMESPACE, &key).await? {
        entry.fetched_ms = 0;
        store::put(host, NAMESPACE, &key, &entry).await?;
    }
    let result = result?;
    emit_updated(host).await?;
    Ok(result)
}

async fn schedule_refresh<H: Host>(host: &H, runtime: &str, key: &str) {
    let req = ScheduleTimerReq {
        timer_id: Some(format!("{REFRESH_CLOUD_LIST_TOPIC}:{key}")),
        delay_ms: REFRESH_DELAY_MS,
        topic: REFRESH_CLOUD_LIST_TOPIC.to_owned(),
        payload: json!({ "runtime": runtime, "key": key }),
        owner_plugin_id: ID.to_owned(),
    };
    let _ = call_void(host, services::TIMER, "schedule", &req).await;
}

fn validate_list(result: &Value) -> Result<(), HostError> {
    if !result["providers"].is_array() {
        return Err(HostError::new(
            "invalid_response",
            "Missing sandbox providers",
        ));
    }
    decode::<ListSandboxesRes>(result.clone())?;
    Ok(())
}

async fn list<H: Host>(
    host: &H,
    runtime: &str,
    key: &str,
    request: Value,
) -> Result<Value, HostError> {
    let cached = match store::get::<CachedList, _>(host, NAMESPACE, key).await? {
        Some(entry) if entry.fresh(&request["input"]) => return Ok(entry.result),
        stale => stale,
    };
    if cached_only(&request["input"]) {
        schedule_refresh(host, runtime, key).await;
        return match cached {
            Some(entry) => Ok(entry.result),
            None => encode(&ListSandboxesRes::default()),
        };
    }
    let result = match host
        .call(services::RUNTIMES, "pool_operation", request)
        .await
    {
        Ok(result) => result,
        Err(error) if transient(&error) => return cached.map(|entry| entry.result).ok_or(error),
        Err(error) => return Err(error),
    };
    validate_list(&result)?;
    let entry = CachedList {
        fetched_ms: clock::current_now_ms(None),
        result,
    };
    store::put(host, NAMESPACE, key, &entry).await?;
    Ok(entry.result)
}

pub(crate) async fn refresh_list<H: Host>(host: &H, event: Value) -> Result<(), HostError> {
    let Some(current_runtime) = runtime(host).await? else {
        return Ok(());
    };
    if event["runtime"]
        .as_str()
        .is_some_and(|expected| expected != current_runtime)
    {
        return Ok(());
    }
    let key = cache_key(host, &current_runtime).await?;
    if event["key"]
        .as_str()
        .is_some_and(|expected| expected != key)
    {
        return Ok(());
    }
    let request = json!({
        "service": services::SANDBOXES,
        "method": "list",
        "input": Value::Null,
    });
    let Ok(result) = host
        .call(services::RUNTIMES, "pool_operation", request)
        .await
    else {
        return Ok(());
    };
    if validate_list(&result).is_err() {
        return Ok(());
    }
    let previous = store::get::<CachedList, _>(host, NAMESPACE, &key).await?;
    let changed = previous.as_ref().map(|entry| &entry.result) != Some(&result);
    let entry = CachedList {
        fetched_ms: clock::current_now_ms(None),
        result,
    };
    store::put(host, NAMESPACE, &key, &entry).await?;
    if changed {
        let _ = emit_updated(host).await;
    }
    Ok(())
}
