use std::sync::{Arc, Weak};
use std::time::Duration;

use crate::kernel::{KernelInner, ServiceCall, ServiceRegistration};
use crate::plugin::{PluginInstance, ServiceOutput};
use crate::scope::{DisposeFn, ScopeId};
use crate::types::{Caller, CallerPolicy, Handle, KernelError, Payload};

#[derive(Clone)]
pub struct Context {
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) mailbox: Arc<crate::kernel::events::Mailbox>,
    pub(crate) inner: Arc<KernelInner>,
    pub(crate) scope: ScopeId,
    pub(crate) caller: Arc<Caller>,
    pub(crate) instance: Weak<dyn PluginInstance>,
}

impl Context {
    fn instance(&self) -> Result<Arc<dyn PluginInstance>, KernelError> {
        self.instance
            .upgrade()
            .ok_or_else(|| KernelError::PluginNotFound(self.owner().to_owned()))
    }

    pub fn scope(&self) -> ScopeId {
        self.scope
    }

    pub fn owner(&self) -> &str {
        match self.caller.as_ref() {
            Caller::Plugin(id) => id,
            Caller::Host => "",
        }
    }

    pub fn fork(&self) -> Result<Context, KernelError> {
        let child_scope = self.inner.fork_scope(self.scope)?;
        Ok(Context {
            inner: Arc::clone(&self.inner),
            #[cfg(not(target_arch = "wasm32"))]
            mailbox: self.mailbox.clone(),
            scope: child_scope,
            caller: Arc::clone(&self.caller),
            instance: self.instance.clone(),
        })
    }

    pub fn provide_service(&self, service: impl Into<String>) -> Result<Handle, KernelError> {
        self.provide_service_with_policy(service, self.instance()?.caller_policy())
    }

    pub fn provide_service_with_policy(
        &self,
        service: impl Into<String>,
        policy: CallerPolicy,
    ) -> Result<Handle, KernelError> {
        self.inner.provide_service(ServiceRegistration {
            scope: self.scope,
            owner: self.owner(),
            service: service.into(),
            instance: self.instance()?,
            policy,
        })
    }

    pub async fn call_service(
        &self,
        service: &str,
        method: &str,
        input: Payload,
    ) -> Result<Payload, KernelError> {
        self.inner
            .call_service(&self.caller, service, method, input)
            .await
    }

    pub async fn call_service_with_timeout(
        &self,
        service: &str,
        method: &str,
        input: Payload,
        timeout: Option<Duration>,
    ) -> Result<Payload, KernelError> {
        self.inner
            .call_service_with_timeout(ServiceCall {
                caller: &self.caller,
                service,
                method,
                input,
                timeout,
            })
            .await
    }

    pub async fn call_service_native(
        &self,
        service: &str,
        method: &str,
        input: Payload,
    ) -> Result<ServiceOutput, KernelError> {
        self.inner
            .call_service_native(&self.caller, service, method, input)
            .await
    }

    pub async fn call_service_native_with_timeout(
        &self,
        service: &str,
        method: &str,
        input: Payload,
        timeout: Option<Duration>,
    ) -> Result<ServiceOutput, KernelError> {
        self.inner
            .call_service_native_with_timeout(ServiceCall {
                caller: &self.caller,
                service,
                method,
                input,
                timeout,
            })
            .await
    }

    pub fn subscribe(&self, topic: impl Into<String>) -> Result<Handle, KernelError> {
        self.inner.subscribe(
            #[cfg(not(target_arch = "wasm32"))]
            self.mailbox.clone(),
            self.scope,
            topic.into(),
            self.instance()?,
        )
    }

    pub fn intercept(
        &self,
        topic: impl Into<String>,
        priority: i32,
    ) -> Result<Handle, KernelError> {
        self.inner
            .intercept(self.scope, topic.into(), priority, self.instance()?)
    }

    pub async fn emit(&self, topic: &str, data: Payload) -> Result<Payload, KernelError> {
        self.inner.emit(topic, data).await
    }

    pub fn on_dispose(&self, cleanup: DisposeFn) -> Result<Handle, KernelError> {
        self.inner.track_custom_disposable(self.scope, cleanup)
    }

    pub fn dispose(&self, handle: Handle) {
        self.inner.dispose_handle(handle);
    }
}
