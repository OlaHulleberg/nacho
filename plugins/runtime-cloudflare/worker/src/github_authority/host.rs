use std::future::Future;
use std::pin::Pin;

use serde_json::Value;

#[derive(Debug, Clone)]
pub(crate) struct HostError {
    pub message: String,
}

impl HostError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

pub(crate) type HostFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

pub(crate) trait AuthorityHost: Sync {
    fn zone(&self) -> &str {
        "root"
    }
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>>;

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<(), HostError>>;
}
