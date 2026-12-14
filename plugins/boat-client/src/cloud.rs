use crate::host::{Host, HostError};
use crate::lease::now_epoch_ms;
use crate::{Connection, store};
use nacho_contracts::timer::ScheduleTimerReq;
use nacho_contracts::{services, topics};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const PROBE_CACHE_NS: &str = "boat_cloud_probe";
const PROBE_CACHE_TTL_MS: u64 = 30_000;
const PROBE_REFRESH_DELAY_MS: u64 = 10;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedProbe {
    probed_at_ms: u64,
    descriptor: Option<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeMode {
    Cached,
    Boot,
    Fresh,
}

pub fn runtime_changed(topic: &str, data: &Value) -> bool {
    topic == topics::UI_UPDATED
        && (data["kind"] == "runtimes" || pool_changed(topic, data))
}

pub fn pool_changed(topic: &str, data: &Value) -> bool {
    topic == topics::UI_UPDATED
        && data["kind"] == "runtime"
        && data["pool_changed"] == true
}

pub struct Pool {
    id: String,
    selected: bool,
}

impl Pool {
    pub fn id(&self) -> &str {
        &self.id
    }

    async fn discover(host: &impl Host) -> Option<Self> {
        if cfg!(all(target_arch = "wasm32", target_os = "unknown")) {
            return None;
        }
        let list = host
            .call(services::RUNTIMES, "list", Value::Null)
            .await
            .ok()?;
        let default = list["default_runtime_id"].as_str().unwrap_or("local");
        let mut ready = list["runtimes"]
            .as_array()?
            .iter()
            .filter(|r| r["enabled"] != false && r["readiness"] == "ready")
            .filter_map(|r| r["id"].as_str())
            .filter(|id| !id.is_empty() && *id != "local");
        let selected = default != "local" && !default.is_empty();
        let id = if selected {
            ready.find(|id| *id == default)?
        } else {
            let only = ready.next()?;
            if ready.next().is_some() {
                return None;
            }
            only
        };
        Some(Self {
            id: id.to_owned(),
            selected,
        })
    }

    pub async fn for_operation<C: std::ops::Deref<Target = Connection>>(
        host: &impl Host,
        registry: &str,
        local_config: impl Future<Output = Result<C, HostError>>,
    ) -> Result<Option<Self>, HostError> {
        if cfg!(all(target_arch = "wasm32", target_os = "unknown")) {
            return Ok(None);
        }
        if let Some(id) = store::get::<String, _>(host, "runtimes", "default")
            .await?
            .filter(|id| !id.is_empty() && id != "local")
        {
            return Ok(Some(Self { id, selected: true }));
        }
        let Some(pool) = Self::discover(host).await else {
            return Ok(None);
        };
        if pool.selected {
            return Ok(Some(pool));
        }
        if !local_config.await?.api_key.trim().is_empty() {
            return Ok(None);
        }
        Ok(pool.probe_cached(host, registry, ProbeMode::Cached, None).await.map(|_| pool))
    }

    pub async fn call(
        &self,
        host: &impl Host,
        service: &str,
        method: &str,
        input: Value,
    ) -> Result<Value, HostError> {
        let mut request =
            json!({"runtime_id":self.id,"service":service,"method":method,"input":input});
        if !self.selected {
            request["require_enrollment"] = Value::Bool(true);
        }
        host.call(services::RUNTIMES, "pool_operation", request)
            .await
    }

    pub async fn ready_descriptor(host: &impl Host, registry: &str) -> Option<Value> {
        Self::discover(host)
            .await?
            .probe_cached(host, registry, ProbeMode::Cached, None)
            .await
    }

    pub async fn ready_descriptor_with_mode(
        host: &impl Host,
        registry: &str,
        mode: ProbeMode,
        refresh: Option<(&str, &str)>,
    ) -> Option<Value> {
        Self::discover(host)
            .await?
            .probe_cached(host, registry, mode, refresh)
            .await
    }

    fn cache_key(&self, registry: &str) -> String {
        format!("{}:{}:{registry}", self.id, self.selected)
    }

    async fn probe_cached(
        &self,
        host: &impl Host,
        registry: &str,
        mode: ProbeMode,
        refresh: Option<(&str, &str)>,
    ) -> Option<Value> {
        let key = self.cache_key(registry);
        let now = now_epoch_ms();
        if mode != ProbeMode::Fresh
            && let Some(cached) = read_cached_probe(host, &key).await
        {
            let fresh = cached.probed_at_ms > 0
                && now
                    .checked_sub(cached.probed_at_ms)
                    .is_some_and(|age| age < PROBE_CACHE_TTL_MS);
            if fresh {
                return cached.descriptor;
            }
            if mode == ProbeMode::Boot {
                if let Some((owner, topic)) = refresh {
                    schedule_probe_refresh(host, owner, topic).await;
                }
                return cached.descriptor;
            }
        }
        let descriptor = self.probe(host, registry).await;
        write_cached_probe(host, &key, now, descriptor.clone()).await;
        descriptor
    }

    async fn probe(&self, host: &impl Host, registry: &str) -> Option<Value> {
        let result = self.call(host, registry, "list", json!({})).await.ok()?;
        let descriptor = match registry {
            services::ACP_REMOTE => result["hosts"]
                .as_array()?
                .iter()
                .find(|h| h["id"] == "boat")?,
            services::SANDBOXES => result["providers"]
                .as_array()?
                .iter()
                .map(|view| &view["provider"])
                .find(|p| p["id"] == "boat")?,
            _ => return None,
        };
        (descriptor["readiness"] == "ready" && descriptor["enabled"] != false)
            .then(|| descriptor.clone())
    }
}

async fn read_cached_probe(host: &impl Host, key: &str) -> Option<CachedProbe> {
    store::get::<CachedProbe, _>(host, PROBE_CACHE_NS, key)
        .await
        .ok()
        .flatten()
}

async fn write_cached_probe(
    host: &impl Host,
    key: &str,
    probed_at_ms: u64,
    descriptor: Option<Value>,
) {
    let entry = CachedProbe {
        probed_at_ms,
        descriptor,
    };
    let _ = store::put(host, PROBE_CACHE_NS, key, &entry).await;
}

async fn schedule_probe_refresh(host: &impl Host, owner: &str, topic: &str) {
    let req = ScheduleTimerReq {
        timer_id: Some(topic.to_owned()),
        delay_ms: PROBE_REFRESH_DELAY_MS,
        topic: topic.to_owned(),
        payload: Value::Null,
        owner_plugin_id: owner.to_owned(),
    };
    let _ = host
        .call(services::TIMER, "schedule", json!(req))
        .await;
}
