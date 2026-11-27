use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use crate::context::Context;
use crate::types::{InterceptOutcome, KernelError, Manifest, Payload};

/// Runtime-agnostic boxed future so `nacho-kernel` compiles cleanly on native and `wasm32`.
#[cfg(not(target_arch = "wasm32"))]
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[cfg(target_arch = "wasm32")]
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

/// Uniform interface implemented by both WASM Component plugins and native/static Rust plugins.
pub trait PluginInstance: Send + Sync {
    /// Static metadata and spatial dependency declarations.
    fn describe(&self) -> Manifest;

    /// Called when all `requires` are satisfied and the plugin mounts in its EffectScope.
    fn mount<'a>(
        &'a self,
        ctx: Context,
        config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>>;

    /// Called immediately before the kernel unwinds this plugin's LIFO disposables.
    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async { Ok(()) })
    }

    /// Dispatch a service call targeting a service provided by this plugin.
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

    /// Dispatch a broadcast event for a topic this plugin subscribed to.
    fn on_event<'a>(
        &'a self,
        topic: &'a str,
        data: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        let _ = (topic, data);
        Box::pin(async { Ok(()) })
    }

    /// Dispatch a waterfall event interceptor registered by this plugin.
    fn on_intercept<'a>(
        &'a self,
        topic: &'a str,
        data: Payload,
    ) -> BoxFuture<'a, Result<InterceptOutcome, KernelError>> {
        let _ = topic;
        Box::pin(async move { Ok(InterceptOutcome::Pass(data)) })
    }
}

/// Strategy for loading plugin artifacts (e.g., Wasmtime `.wasm` components or CF Dynamic Workers).
pub trait PluginLoader: Send + Sync {
    fn load(&self, bytes: &[u8]) -> Result<Arc<dyn PluginInstance>, KernelError>;
}
