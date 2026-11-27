use std::sync::Arc;

use crate::kernel::KernelInner;
use crate::plugin::PluginInstance;
use crate::scope::{DisposeFn, ScopeId};
use crate::types::{Handle, KernelError, Payload, PluginId};

/// Cordis execution context bound to a specific [`ScopeId`] and owning [`PluginId`].
///
/// Every capability registration (`provide_service`, `subscribe`, `intercept`, `on_dispose`)
/// attaches a cleanup handler to this context's `EffectScope`, guaranteeing complete LIFO
/// teardown when the scope or plugin is disposed.
#[derive(Clone)]
pub struct Context {
    pub(crate) inner: Arc<KernelInner>,
    pub(crate) scope: ScopeId,
    pub(crate) owner: PluginId,
    pub(crate) instance: Arc<dyn PluginInstance>,
}

impl Context {
    pub fn scope(&self) -> ScopeId {
        self.scope
    }

    pub fn owner(&self) -> &str {
        &self.owner
    }

    /// Create a nested child `Context` whose `EffectScope` is automatically unwound
    /// before this parent context disposes.
    pub fn fork(&self) -> Result<Context, KernelError> {
        let child_scope = self.inner.fork_scope(self.scope)?;
        Ok(Context {
            inner: Arc::clone(&self.inner),
            scope: child_scope,
            owner: self.owner.clone(),
            instance: Arc::clone(&self.instance),
        })
    }

    /// Register a service key backed by this plugin. Automatically unregistered on scope disposal.
    pub fn provide_service(&self, service: impl Into<String>) -> Result<Handle, KernelError> {
        self.inner.provide_service(
            self.scope,
            &self.owner,
            service.into(),
            Arc::clone(&self.instance),
        )
    }

    /// Invoke any active service in the kernel.
    pub async fn call_service(
        &self,
        service: &str,
        method: &str,
        input: Payload,
    ) -> Result<Payload, KernelError> {
        self.inner.call_service(service, method, input).await
    }

    /// Subscribe to broadcast events on `topic`. Automatically unsubscribed on scope disposal.
    pub fn subscribe(&self, topic: impl Into<String>) -> Result<Handle, KernelError> {
        self.inner.subscribe(
            self.scope,
            &self.owner,
            topic.into(),
            Arc::clone(&self.instance),
        )
    }

    /// Register a waterfall interceptor on `topic` (lower priority runs first).
    /// Automatically unregistered on scope disposal.
    pub fn intercept(
        &self,
        topic: impl Into<String>,
        priority: i32,
    ) -> Result<Handle, KernelError> {
        self.inner.intercept(
            self.scope,
            &self.owner,
            topic.into(),
            priority,
            Arc::clone(&self.instance),
        )
    }

    /// Emit an event into the kernel bus (runs interceptors, then delivers to subscribers).
    pub async fn emit(&self, topic: &str, data: Payload) -> Result<Payload, KernelError> {
        self.inner.emit(topic, data).await
    }

    /// Attach a custom cleanup closure to this context's LIFO disposal stack.
    pub fn on_dispose(&self, cleanup: DisposeFn) -> Result<Handle, KernelError> {
        self.inner.track_custom_disposable(self.scope, cleanup)
    }

    /// Explicitly dispose a single handle early.
    pub fn dispose(&self, handle: Handle) {
        self.inner.dispose_handle(handle);
    }

    /// Dispose this context's entire `EffectScope` (and all child forks) immediately.
    pub fn dispose_self(&self) {
        self.inner.dispose_scope(self.scope);
    }
}
