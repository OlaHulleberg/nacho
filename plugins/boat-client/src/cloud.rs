use crate::host::{Host, HostError};
use crate::{Connection, store};
use nacho_contracts::{services, topics};
use serde_json::{Value, json};

pub fn runtime_changed(topic: &str, data: &Value) -> bool {
    topic == topics::UI_UPDATED
        && (data["kind"] == "runtimes"
            || (data["kind"] == "runtime" && data["pool_changed"] == true))
}

pub struct Pool {
    id: String,
    selected: bool,
}

impl Pool {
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
        Ok(pool.probe(host, registry).await.map(|_| pool))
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
        Self::discover(host).await?.probe(host, registry).await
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
