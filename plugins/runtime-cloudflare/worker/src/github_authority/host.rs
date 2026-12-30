use std::future::Future;
use std::pin::Pin;

use serde_json::Value;

#[derive(Debug, Clone)]
pub(crate) struct HostError {
    #[allow(dead_code)]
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
