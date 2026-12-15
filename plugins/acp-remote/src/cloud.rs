use nacho_contracts::acp_remote::{AcpAuthState, AcpHostReadiness, ListAcpRemoteRes};
use nacho_contracts::providers::{ProviderPreset, RegisterProviderReq};
use nacho_contracts::services;
use nacho_contracts::timer::ScheduleTimerReq;
use serde_json::{Value, json};

use crate::api::{emit_updated, preset_for_harness};
use crate::host::{Host, HostError, call_void, decode, encode};
use crate::manifest::{ID, NAMESPACE, REFRESH_CLOUD_LIST_TOPIC};
use crate::store;
use crate::updates::now_epoch_ms;

#[derive(serde::Deserialize)]
pub(crate) struct Projection {
    #[serde(flatten)]
    pub snapshot: ListAcpRemoteRes,
    #[serde(default)]
    pub fast_text_ready: bool,
    #[serde(default)]
    pub dismissed: std::collections::BTreeMap<String, String>,
}

pub(crate) async fn runtime<H: Host>(host: &H) -> Result<Option<String>, HostError> {
    Ok(store::get::<String, _>(host, "runtimes", "default")
        .await?
        .filter(|id| id != "local"))
}

pub(crate) async fn selected<H: Host>(host: &H) -> Result<bool, HostError> {
    Ok(runtime(host).await?.is_some())
}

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
            && now_epoch_ms()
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

pub(crate) async fn cached<H: Host>(
    host: &H,
    runtime: &str,
) -> Result<Option<Projection>, HostError> {
    let key = cache_key(host, runtime).await?;
    let cached = store::get::<CachedList, _>(host, NAMESPACE, &key).await?;
    cached.map(|entry| decode(entry.result)).transpose()
}

pub(crate) async fn ensure_synced_for_discovery<H: Host>(
    host: &H,
    runtime: &str,
) -> Result<bool, HostError> {
    let key = cache_key(host, runtime).await?;
    let cached = store::get::<CachedList, _>(host, NAMESPACE, &key).await?;
    if let Some(entry) = &cached
        && entry.fresh(&Value::Null)
        && let Ok(projection) = decode::<Projection>(entry.result.clone())
    {
        sync_providers(host, projection.snapshot, &entry.result).await?;
        return Ok(true);
    }
    match fetch_list(host).await {
        Ok(result) => {
            project(host, &key, result).await?;
            Ok(true)
        }
        Err(error) if transient(&error) => {
            if let Some(entry) = cached
                && let Ok(projection) = decode::<Projection>(entry.result.clone())
            {
                sync_providers(host, projection.snapshot, &entry.result).await?;
                schedule_refresh(host, runtime, &key).await;
                return Ok(true);
            }
            schedule_refresh(host, runtime, &key).await;
            Ok(false)
        }
        Err(error) => {
            schedule_refresh(host, runtime, &key).await;
            Err(error)
        }
    }
}

pub(crate) async fn sync_cached_providers<H: Host>(
    host: &H,
    runtime: &str,
) -> Result<bool, HostError> {
    ensure_synced_for_discovery(host, runtime).await
}

pub(crate) async fn reconcile_on_update<H: Host>(
    host: &H,
    runtime: &str,
    force_refresh: bool,
) -> Result<(), HostError> {
    let key = cache_key(host, runtime).await?;
    if let Some(entry) = store::get::<CachedList, _>(host, NAMESPACE, &key).await?
        && let Ok(projection) = decode::<Projection>(entry.result.clone())
    {
        sync_providers(host, projection.snapshot, &entry.result).await?;
        if force_refresh || !entry.fresh(&Value::Null) {
            schedule_refresh(host, runtime, &key).await;
        }
        return Ok(());
    }
    let _ = ensure_synced_for_discovery(host, runtime).await;
    Ok(())
}

fn complete_list(result: &Value) -> bool {
    result["hosts"].is_array() && result["harnesses"].is_array()
}

async fn fetch_list<H: Host>(host: &H) -> Result<Value, HostError> {
    let request = json!({
        "service":services::ACP_REMOTE,"method":"list","input":{"include_catalogs":true}
    });
    let result = host
        .call(services::RUNTIMES, "pool_operation", request)
        .await?;
    if !complete_list(&result) {
        return Err(HostError::new("invalid_response", "Incomplete agent list"));
    }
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

async fn list<H: Host>(
    host: &H,
    runtime: &str,
    key: &str,
    input: &Value,
) -> Result<Value, HostError> {
    let cached = match store::get::<CachedList, _>(host, NAMESPACE, key).await? {
        Some(entry) if entry.fresh(input) => return Ok(entry.result),
        stale => stale,
    };
    if cached_only(input) {
        schedule_refresh(host, runtime, key).await;
        return match cached {
            Some(entry) => Ok(entry.result),
            None => encode(&ListAcpRemoteRes::default()),
        };
    }
    match fetch_list(host).await {
        Ok(result) => project(host, key, result).await,
        Err(error) if transient(&error) => cached.map(|entry| entry.result).ok_or(error),
        Err(error) => Err(error),
    }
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
    let Ok(result) = fetch_list(host).await else {
        return Ok(());
    };
    let _ = project(host, &key, result).await;
    Ok(())
}

fn needs_projection(service: &str, method: &str) -> bool {
    if service == crate::manifest::UPDATE_SERVICE && matches!(method, "list" | "set_policy") {
        return false;
    }
    !(service == services::ACP_REMOTE
        && matches!(
            method,
            "list"
                | "complete"
                | "read_usage_limits"
                | "list_models"
                | "list_models_batch"
                | "auth_status"
                | "list_integrations"
        ))
}

pub(crate) async fn forward<H: Host>(
    host: &H,
    runtime: &str,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    let key = cache_key(host, runtime).await?;
    if service == services::ACP_REMOTE && method == "list" {
        return list(host, runtime, &key, &input).await;
    }
    let refresh = needs_projection(service, method);
    let request = json!({
        "service":service,"method":method,"input":input,"include_acp_projection":refresh
    });
    let mut response = host
        .call(services::RUNTIMES, "pool_operation", request)
        .await;
    if !refresh {
        if let Ok(result) = &response {
            patch_cached_read(host, runtime, &key, method, result).await;
        }
        return response;
    }
    if let Ok(result) = &mut response
        && let Some(snapshot) = result.get_mut("acp_projection")
    {
        if complete_list(snapshot) {
            project(host, &key, snapshot.take()).await?;
        } else {
            invalidate(host, &key).await?;
        }
        return Ok(result["result"].take());
    }
    invalidate(host, &key).await?;
    let result = response?;
    if let Ok(snapshot) = fetch_list(host).await {
        project(host, &key, snapshot).await?;
    }
    Ok(result)
}

enum PatchChange {
    Unchanged,
    Updated,
    NeedsRefresh,
}

async fn patch_cached_read<H: Host>(
    host: &H,
    runtime: &str,
    key: &str,
    method: &str,
    value: &Value,
) {
    let field = match method {
        "auth_status" => "auth_statuses",
        "list_integrations" => "harness_integrations",
        _ => return,
    };
    let Some(harness_id) = value.get("harness_id").and_then(Value::as_str) else {
        return;
    };
    let Ok(Some(mut entry)) = store::get::<CachedList, _>(host, NAMESPACE, key).await else {
        return;
    };
    let change = upsert_harness_entry(&mut entry.result, field, harness_id, value);
    if matches!(change, PatchChange::Unchanged) {
        return;
    }
    if method == "auth_status"
        && value.get("state").and_then(Value::as_str) == Some("signed_out")
        && let Some(catalogs) = entry.result.get_mut("catalogs").and_then(Value::as_object_mut)
    {
        catalogs.remove(harness_id);
    }
    if matches!(change, PatchChange::NeedsRefresh) {
        entry.fetched_ms = 0;
    }
    let _ = store::put(host, NAMESPACE, key, &entry).await;
    let _ = emit_updated(host).await;
    if method == "auth_status"
        && let Ok(projection) = decode::<Projection>(entry.result.clone())
    {
        let _ = sync_providers(host, projection.snapshot, &entry.result).await;
    }
    if matches!(change, PatchChange::NeedsRefresh) {
        schedule_refresh(host, runtime, key).await;
    }
}

fn upsert_harness_entry(
    root: &mut Value,
    field: &str,
    harness_id: &str,
    value: &Value,
) -> PatchChange {
    let Some(obj) = root.as_object_mut() else {
        return PatchChange::Unchanged;
    };
    let list = obj
        .entry(field.to_owned())
        .or_insert_with(|| Value::Array(Vec::new()));
    let Some(arr) = list.as_array_mut() else {
        return PatchChange::Unchanged;
    };
    if let Some(existing) = arr
        .iter_mut()
        .find(|item| item.get("harness_id").and_then(Value::as_str) == Some(harness_id))
    {
        if existing == value {
            return PatchChange::Unchanged;
        }
        let state_changed =
            field == "harness_integrations" || existing.get("state") != value.get("state");
        *existing = value.clone();
        return if state_changed {
            PatchChange::NeedsRefresh
        } else {
            PatchChange::Updated
        };
    }
    arr.push(value.clone());
    PatchChange::NeedsRefresh
}

async fn invalidate<H: Host>(host: &H, key: &str) -> Result<(), HostError> {
    if let Some(mut entry) = store::get::<CachedList, _>(host, NAMESPACE, key).await? {
        entry.fetched_ms = 0;
        store::put(host, NAMESPACE, key, &entry).await?;
    }
    Ok(())
}

async fn project<H: Host>(host: &H, key: &str, result: Value) -> Result<Value, HostError> {
    let projection: Projection = decode(result.clone())?;
    let previous = store::get::<CachedList, _>(host, NAMESPACE, key).await?;
    let changed = previous.as_ref().map(|entry| &entry.result) != Some(&result);
    let entry = CachedList {
        fetched_ms: now_epoch_ms(),
        result,
    };
    store::put(host, NAMESPACE, key, &entry).await?;
    if changed {
        emit_updated(host).await?;
    }
    sync_providers(host, projection.snapshot, &entry.result).await?;
    Ok(entry.result)
}

async fn sync_providers<H: Host>(
    host: &H,
    snapshot: ListAcpRemoteRes,
    result: &Value,
) -> Result<(), HostError> {
    let host_ready = snapshot.hosts.iter().any(|desc| {
        desc.id == snapshot.active_host_id
            && desc.enabled
            && desc.readiness == AcpHostReadiness::Ready
    });
    let mut desired = std::collections::BTreeMap::new();
    for harness in snapshot.harnesses {
        let signed_in = harness.auth.is_none()
            || snapshot.auth_statuses.iter().any(|status| {
                status.harness_id == harness.id && status.state == AcpAuthState::SignedIn
            });
        if !host_ready || !harness.enabled || !signed_in {
            continue;
        }
        let catalog = decode(result["catalogs"][&harness.id].clone()).ok();
        let preset = preset_for_harness(
            &harness,
            catalog.as_ref(),
            true,
            result["fast_text_ready"] == true,
        );
        desired.insert(preset.id.clone(), preset);
    }
    let existing = store::list::<ProviderPreset, _>(host, "providers_reg", "acp_").await?;
    let existing: std::collections::BTreeMap<String, ProviderPreset> =
        existing.into_iter().collect();
    for (id, preset) in &desired {
        if existing.get(id) != Some(preset) {
            let req = RegisterProviderReq {
                preset: preset.clone(),
            };
            let _ = call_void(host, services::PROVIDERS, "register_provider", &req).await;
        }
    }
    for id in existing.keys() {
        if !desired.contains_key(id) {
            let _ = call_void(
                host,
                services::PROVIDERS,
                "unregister_provider",
                &json!({ "id": id }),
            )
            .await;
        }
    }
    Ok(())
}
