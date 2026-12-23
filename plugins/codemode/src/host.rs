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
    fn javascript<'a>(
        &'a self,
        request: &'a nacho_contracts::exec::ExecRequest,
        bindings: Value,
    ) -> HostFuture<'a, Result<nacho_contracts::exec::ExecResult, HostError>> {
        Box::pin(async move {
            if !bindings.is_null() {
                return Err(HostError::new(
                    "unsupported_bindings",
                    "This backend cannot enforce CodeMode bindings",
                ));
            }
            let input = encode(request)?;
            decode(
                self.call(nacho_contracts::services::EXEC, "exec", input)
                    .await?,
            )
        })
    }

    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>>;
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
