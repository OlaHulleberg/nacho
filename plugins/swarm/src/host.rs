use std::future::Future;
use std::pin::Pin;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

#[derive(Debug, Clone)]
pub(crate) struct HostError {
    pub code: String,
    pub message: String,
}

impl HostError {
    pub(crate) fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) type HostFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) type HostFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub(crate) trait Host: Sync {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>>;

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<(), HostError>>;

    fn can_spawn(&self) -> bool {
        false
    }

    fn spawn_call(&self, _service: String, _method: String, _input: Value) -> bool {
        false
    }
}

pub(crate) async fn call_json<H, Req, Res>(
    host: &H,
    service: &str,
    method: &str,
    request: &Req,
) -> Result<Res, HostError>
where
    H: Host,
    Req: Serialize,
    Res: DeserializeOwned,
{
    let input = serde_json::to_value(request)
        .map_err(|error| HostError::new("serialize", error.to_string()))?;
    let output = host.call(service, method, input).await?;
    serde_json::from_value(output).map_err(|error| HostError::new("deserialize", error.to_string()))
}

pub(crate) async fn call_void<H, Req>(
    host: &H,
    service: &str,
    method: &str,
    request: &Req,
) -> Result<(), HostError>
where
    H: Host,
    Req: Serialize,
{
    let input = serde_json::to_value(request)
        .map_err(|error| HostError::new("serialize", error.to_string()))?;
    let _ = host.call(service, method, input).await?;
    Ok(())
}

pub(crate) fn encode<T: Serialize>(value: &T) -> Result<Value, HostError> {
    serde_json::to_value(value).map_err(|error| HostError::new("serialize", error.to_string()))
}

pub(crate) fn decode<T: DeserializeOwned>(value: Value) -> Result<T, HostError> {
    serde_json::from_value(value).map_err(|error| HostError::new("deserialize", error.to_string()))
}

pub(crate) fn service_unavailable(error: &HostError) -> bool {
    error.code == "unknown_service"
        || error.code == "service_not_found"
        || error.message.contains("service not found")
        || error.message.contains("not found")
}

pub(crate) async fn narrow(host: &impl Host, parent: &str, child: &str) -> Result<(), HostError> {
    use nacho_contracts::{
        permissions::{ROOT_ZONE_ID, ZONES_NAMESPACE},
        services,
    };
    let key = serde_json::json!({"namespace":ZONES_NAMESPACE,"key":parent});
    let record: nacho_contracts::storage::KvGetRes =
        call_json(host, services::STORAGE, "kv_get", &key).await?;
    let parent_zone_id = if record.value.is_some() {
        parent
    } else {
        ROOT_ZONE_ID
    };
    let req = serde_json::json!({"zone_id":child,"parent_zone_id":parent_zone_id});
    match host.call(services::PERMISSIONS, "narrow", req).await {
        Err(e)
            if matches!(e.code.as_str(), "unknown_service" | "service_not_found")
                || e.message
                    .contains(&format!("service '{}' not found", services::PERMISSIONS)) =>
        {
            Ok(())
        }
        Err(e) => Err(e),
        Ok(_) => Ok(()),
    }
}
