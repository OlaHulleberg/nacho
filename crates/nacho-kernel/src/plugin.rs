use std::any::Any;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use crate::context::Context;
use crate::types::{Caller, CallerPolicy, InterceptOutcome, KernelError, Manifest, Payload};

#[cfg(not(target_arch = "wasm32"))]
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[cfg(target_arch = "wasm32")]
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

pub type NativeValue = Arc<dyn Any + Send + Sync>;

pub enum NativeInvoke<'a> {
    Ready(Result<NativeValue, KernelError>),
    Pending(BoxFuture<'a, Result<NativeValue, KernelError>>),
    Unsupported(Payload),
}

pub enum ServiceOutput {
    Native(NativeValue),
    Payload(Payload),
}

pub trait PluginInstance: Send + Sync {
    fn describe(&self) -> Manifest;

    fn icon(&self) -> Option<&'static str> {
        None
    }

    fn caller_policy(&self) -> CallerPolicy {
        CallerPolicy::AllowAll
    }

    fn max_concurrency(&self) -> Option<usize> {
        None
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>>;

    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async { Ok(()) })
    }

    fn invoke_service<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        let _ = (service, method, input);
        Box::pin(async {
            Err(KernelError::plugin(
                "unimplemented",
                "plugin does not implement invoke_service",
            ))
        })
    }

    fn try_invoke_sync(
        &self,
        caller: &Caller,
        service: &str,
        method: &str,
        input: Payload,
    ) -> Result<Result<Payload, KernelError>, Payload> {
        let _ = (caller, service, method);
        Err(input)
    }

    fn invoke_native<'a>(
        &'a self,
        caller: &'a Caller,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> NativeInvoke<'a> {
        let _ = (caller, service, method);
        NativeInvoke::Unsupported(input)
    }

    fn invoke_service_with_caller<'a>(
        &'a self,
        caller: &'a Caller,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        let _ = caller;
        self.invoke_service(service, method, input)
    }

    fn try_on_event_sync(&self, topic: &str, data: &Payload) -> bool {
        let _ = (topic, data);
        false
    }

    fn on_event<'a>(
        &'a self,
        topic: &'a str,
        data: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        let _ = (topic, data);
        Box::pin(async { Ok(()) })
    }

    fn on_intercept<'a>(
        &'a self,
        topic: &'a str,
        data: Payload,
    ) -> BoxFuture<'a, Result<InterceptOutcome, KernelError>> {
        let _ = topic;
        Box::pin(async move { Ok(InterceptOutcome::Pass(data)) })
    }
}

pub trait PluginLoader: Send + Sync {
    fn load(&self, bytes: &[u8]) -> Result<Arc<dyn PluginInstance>, KernelError>;
}
