use std::future::Future;
use std::pin::Pin;
#[cfg(target_arch = "wasm32")]
use std::task::{Context, Poll, Waker};

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) type HostFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[cfg(target_arch = "wasm32")]
pub(crate) type HostFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

#[derive(Debug, Clone, PartialEq, Eq)]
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

pub(crate) trait Host: Sync {
    fn live(&self) -> &Progress;

    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>>;

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<(), HostError>>;
}

pub(crate) fn encode<T: Serialize>(value: &T) -> Result<Value, HostError> {
    serde_json::to_value(value).map_err(|error| HostError::new("encode", error.to_string()))
}

pub(crate) fn decode<T: DeserializeOwned>(value: Value) -> Result<T, HostError> {
    serde_json::from_value(value).map_err(|error| HostError::new("decode", error.to_string()))
}

pub(crate) async fn call_json<H: Host, Req: Serialize, Res: DeserializeOwned>(
    host: &H,
    service: &str,
    method: &str,
    request: &Req,
) -> Result<Res, HostError> {
    let response = host.call(service, method, encode(request)?).await?;
    decode(response)
}

pub(crate) async fn call_void<H: Host, Req: Serialize>(
    host: &H,
    service: &str,
    method: &str,
    request: &Req,
) -> Result<(), HostError> {
    let _ = host.call(service, method, encode(request)?).await?;
    Ok(())
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let mut context = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(value) = future.as_mut().poll(&mut context) {
            return value;
        }
    }
}

#[derive(Default)]
pub(crate) struct Progress {
    pub syncing: Operation,
    pub updating: Operation,
}

#[derive(Default)]
pub(crate) struct Operation(std::sync::Mutex<Vec<String>>);

pub(crate) struct Guard<'a>(&'a Operation);

impl Operation {
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<String>> {
        self.0.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub fn ids(&self) -> Vec<String> {
        self.lock().clone()
    }

    pub fn start(&self, ids: &[String]) -> Result<Guard<'_>, HostError> {
        let mut active = self.lock();
        if !active.is_empty() {
            return Err(HostError::new(
                "busy",
                "Already in progress. Try again shortly.",
            ));
        }
        *active = ids.to_vec();
        Ok(Guard(self))
    }
}

impl Guard<'_> {
    pub fn remaining(&self, ids: &[String]) {
        *self.0.lock() = ids.to_vec();
    }
}

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        self.0.lock().clear();
    }
}
