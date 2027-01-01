pub mod ephemeral;
pub mod output;
mod caller;
mod poll;

pub use poll::poll_once;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginScope {
    #[default]
    Session,
    Singleton,
    Ui,
    Client,
}

#[cfg(all(feature = "core", target_arch = "wasm32", not(target_os = "wasi")))]
#[doc(hidden)]
pub mod core;
#[cfg(all(feature = "core", target_arch = "wasm32", not(target_os = "wasi")))]
pub use core::{now_ms, random_fill};

#[cfg(not(all(feature = "core", target_arch = "wasm32", not(target_os = "wasi"))))]
#[doc(hidden)]
#[macro_export]
macro_rules! __export_core_plugin {
    ($plugin_ty:ident) => {};
}

#[cfg(any(not(target_arch = "wasm32"), target_os = "wasi"))]
mod platform;
#[cfg(any(not(target_arch = "wasm32"), target_os = "wasi"))]
pub use platform::{now_ms, random_fill};

use std::sync::Mutex;

use serde::{Deserialize, Serialize};

pub use caller::{Caller, CallerPolicy};

static DEFAULT_CALLER_POLICY: Mutex<CallerPolicy> = Mutex::new(CallerPolicy::AllowAll);

#[doc(hidden)]
pub fn __set_default_caller_policy(policy: CallerPolicy) {
    *DEFAULT_CALLER_POLICY
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = policy;
}

#[cfg(all(target_arch = "wasm32", any(target_os = "wasi", feature = "core")))]
fn default_caller_policy() -> CallerPolicy {
    DEFAULT_CALLER_POLICY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

#[cfg(all(target_arch = "wasm32", target_os = "wasi"))]
pub mod bindings {
    wit_bindgen::generate!({
        path: "../nacho-wit/wit",
        world: "plugin",
        pub_export_macro: true,
        export_macro_name: "__export_wit_plugin",
    });
}

#[derive(Debug, Clone)]
pub struct Manifest {
    pub id: String,
    pub version: String,
    pub provides: Vec<String>,
    pub requires: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Payload {
    pub content_type: String,
    pub body: Vec<u8>,
}

impl Payload {
    pub const JSON: &'static str = "application/json";

    pub fn empty() -> Self {
        Self {
            content_type: "application/octet-stream".into(),
            body: Vec::new(),
        }
    }

    pub fn json<T: Serialize>(value: &T) -> Result<Self, PluginError> {
        let body = serde_json::to_vec(value)
            .map_err(|e| PluginError::new("serialize", e.to_string()))?;
        Ok(Self {
            content_type: Self::JSON.into(),
            body,
        })
    }

    pub fn parse_json<T: for<'de> Deserialize<'de>>(&self) -> Result<T, PluginError> {
        serde_json::from_slice(&self.body)
            .map_err(|e| PluginError::new("deserialize", e.to_string()))
    }
}

#[derive(Debug, Clone)]
pub enum InterceptOutcome {
    Pass(Payload),
    Halt(Payload),
}

#[derive(Debug, Clone)]
pub struct PluginError {
    pub code: String,
    pub message: String,
}

impl PluginError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PluginCtx;

impl PluginCtx {
    #[cfg(all(target_arch = "wasm32", target_os = "wasi"))]
    pub fn provide_service(&self, service: &str) -> Result<u64, PluginError> {
        let policy = default_caller_policy();
        if matches!(policy, CallerPolicy::AllowAll) {
            bindings::nacho::kernel::host::provide_service(service).map_err(Into::into)
        } else {
            self.provide_service_with_policy(service, &policy)
        }
    }

    #[cfg(not(all(target_arch = "wasm32", any(target_os = "wasi", feature = "core"))))]
    pub fn provide_service(&self, _service: &str) -> Result<u64, PluginError> {
        Err(PluginError::new("host_only", "PluginCtx requires wasm32-wasip2 guest target"))
    }

    #[cfg(all(target_arch = "wasm32", target_os = "wasi"))]
    pub fn provide_service_with_policy(
        &self,
        service: &str,
        policy: &CallerPolicy,
    ) -> Result<u64, PluginError> {
        let wit_policy: bindings::nacho::kernel::types::CallerPolicy = policy.clone().into();
        bindings::nacho::kernel::host::provide_service_scoped(service, &wit_policy)
            .map_err(Into::into)
    }

    #[cfg(not(all(target_arch = "wasm32", any(target_os = "wasi", feature = "core"))))]
    pub fn provide_service_with_policy(
        &self,
        _service: &str,
        _policy: &CallerPolicy,
    ) -> Result<u64, PluginError> {
        Err(PluginError::new("host_only", "PluginCtx requires wasm32-wasip2 guest target"))
    }

    #[cfg(all(target_arch = "wasm32", target_os = "wasi"))]
    pub fn current_caller(&self) -> Option<Caller> {
        bindings::nacho::kernel::host::current_caller().map(Into::into)
    }

    #[cfg(not(all(target_arch = "wasm32", any(target_os = "wasi", feature = "core"))))]
    pub fn current_caller(&self) -> Option<Caller> {
        None
    }

    #[cfg(all(target_arch = "wasm32", target_os = "wasi"))]
    pub fn call_service(
        &self,
        service: &str,
        method: &str,
        input: Payload,
    ) -> Result<Payload, PluginError> {
        bindings::nacho::kernel::host::call_service(service, method, &input.into())
            .map(Into::into)
            .map_err(Into::into)
    }

    #[cfg(not(all(target_arch = "wasm32", any(target_os = "wasi", feature = "core"))))]
    pub fn call_service(
        &self,
        _service: &str,
        _method: &str,
        _input: Payload,
    ) -> Result<Payload, PluginError> {
        Err(PluginError::new("host_only", "PluginCtx requires wasm32-wasip2 guest target"))
    }

    pub fn call_json<Req: Serialize, Res: for<'de> Deserialize<'de>>(
        &self,
        service: &str,
        method: &str,
        req: &Req,
    ) -> Result<Res, PluginError> {
        let res = self.call_service(service, method, Payload::json(req)?)?;
        res.parse_json()
    }

    #[cfg(all(target_arch = "wasm32", target_os = "wasi"))]
    pub fn subscribe(&self, topic: &str) -> Result<u64, PluginError> {
        bindings::nacho::kernel::host::subscribe(topic).map_err(Into::into)
    }

    #[cfg(not(all(target_arch = "wasm32", any(target_os = "wasi", feature = "core"))))]
    pub fn subscribe(&self, _topic: &str) -> Result<u64, PluginError> {
        Err(PluginError::new("host_only", "PluginCtx requires wasm32-wasip2 guest target"))
    }

    #[cfg(all(target_arch = "wasm32", target_os = "wasi"))]
    pub fn intercept(&self, topic: &str, priority: i32) -> Result<u64, PluginError> {
        bindings::nacho::kernel::host::intercept(topic, priority).map_err(Into::into)
    }

    #[cfg(not(all(target_arch = "wasm32", any(target_os = "wasi", feature = "core"))))]
    pub fn intercept(&self, _topic: &str, _priority: i32) -> Result<u64, PluginError> {
        Err(PluginError::new("host_only", "PluginCtx requires wasm32-wasip2 guest target"))
    }

    #[cfg(all(target_arch = "wasm32", target_os = "wasi"))]
    pub fn emit(&self, topic: &str, data: Payload) -> Result<Payload, PluginError> {
        bindings::nacho::kernel::host::emit(topic, &data.into())
            .map(Into::into)
            .map_err(Into::into)
    }

    #[cfg(not(all(target_arch = "wasm32", any(target_os = "wasi", feature = "core"))))]
    pub fn emit(&self, _topic: &str, _data: Payload) -> Result<Payload, PluginError> {
        Err(PluginError::new("host_only", "PluginCtx requires wasm32-wasip2 guest target"))
    }

    pub fn emit_json<T: Serialize>(&self, topic: &str, value: &T) -> Result<Payload, PluginError> {
        self.emit(topic, Payload::json(value)?)
    }

    #[cfg(all(target_arch = "wasm32", target_os = "wasi"))]
    pub fn dispose(&self, handle: u64) {
        bindings::nacho::kernel::host::dispose(handle);
    }

    #[cfg(not(all(target_arch = "wasm32", any(target_os = "wasi", feature = "core"))))]
    pub fn dispose(&self, _handle: u64) {}

    #[cfg(all(target_arch = "wasm32", target_os = "wasi"))]
    pub fn log(&self, level: &str, message: &str) {
        bindings::nacho::kernel::host::log(level, message);
    }

    #[cfg(not(all(target_arch = "wasm32", any(target_os = "wasi", feature = "core"))))]
    pub fn log(&self, _level: &str, _message: &str) {}
}

pub trait NachoPlugin: Default + 'static {
    fn describe(&self) -> Manifest;

    fn scope(&self) -> PluginScope {
        PluginScope::Session
    }

    fn caller_policy(&self) -> CallerPolicy {
        CallerPolicy::AllowAll
    }

    fn mount(&self, ctx: PluginCtx, config: Payload) -> Result<(), PluginError>;

    fn unmount(&self, _ctx: PluginCtx) -> Result<(), PluginError> {
        Ok(())
    }

    fn invoke_service(
        &self,
        _ctx: PluginCtx,
        service: &str,
        method: &str,
        _input: Payload,
    ) -> Result<Payload, PluginError> {
        Err(PluginError::new(
            "unimplemented",
            format!("unhandled service call {service}.{method}"),
        ))
    }

    fn on_event(
        &self,
        _ctx: PluginCtx,
        _topic: &str,
        _data: Payload,
    ) -> Result<(), PluginError> {
        Ok(())
    }

    fn on_intercept(
        &self,
        _ctx: PluginCtx,
        _topic: &str,
        data: Payload,
    ) -> Result<InterceptOutcome, PluginError> {
        Ok(InterceptOutcome::Pass(data))
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "wasi"))]
mod wit_conversions {
    use super::*;
    use crate::bindings::nacho::kernel::types as wit;

    impl From<Manifest> for wit::Manifest {
        fn from(m: Manifest) -> Self {
            Self {
                id: m.id,
                version: m.version,
                provides: m.provides,
                requires: m.requires,
            }
        }
    }

    impl From<Payload> for wit::Payload {
        fn from(p: Payload) -> Self {
            Self {
                content_type: p.content_type,
                body: p.body,
            }
        }
    }

    impl From<wit::Payload> for Payload {
        fn from(p: wit::Payload) -> Self {
            Self {
                content_type: p.content_type,
                body: p.body,
            }
        }
    }

    impl From<InterceptOutcome> for wit::InterceptOutcome {
        fn from(o: InterceptOutcome) -> Self {
            match o {
                InterceptOutcome::Pass(p) => Self::Pass(p.into()),
                InterceptOutcome::Halt(p) => Self::Halt(p.into()),
            }
        }
    }

    impl From<PluginError> for wit::PluginError {
        fn from(e: PluginError) -> Self {
            Self {
                code: e.code,
                message: e.message,
            }
        }
    }

    impl From<wit::PluginError> for PluginError {
        fn from(e: wit::PluginError) -> Self {
            Self {
                code: e.code,
                message: e.message,
            }
        }
    }

    impl From<wit::Caller> for Caller {
        fn from(c: wit::Caller) -> Self {
            match c {
                wit::Caller::Host => Self::Host,
                wit::Caller::Plugin(id) => Self::Plugin(id),
            }
        }
    }

    impl From<CallerPolicy> for wit::CallerPolicy {
        fn from(p: CallerPolicy) -> Self {
            match p {
                CallerPolicy::AllowAll => Self::AllowAll,
                CallerPolicy::AllowList {
                    allow_host,
                    plugins,
                } => Self::AllowList(wit::AllowedCallers {
                    allow_host,
                    plugins: plugins.into_iter().collect(),
                }),
            }
        }
    }
}

#[macro_export]
macro_rules! export_plugin {
    ($plugin_ty:ident) => {
        $crate::__export_core_plugin!($plugin_ty);
        #[cfg(all(target_arch = "wasm32", target_os = "wasi"))]
        mod __nacho_export {
            use super::$plugin_ty;
            use std::sync::OnceLock;
            use $crate::bindings::exports::nacho::kernel::lifecycle::Guest;
            use $crate::bindings::nacho::kernel::types as wit;
            use $crate::{NachoPlugin, PluginCtx};

            static INSTANCE: OnceLock<$plugin_ty> = OnceLock::new();

            fn instance() -> &'static $plugin_ty {
                INSTANCE.get_or_init(<$plugin_ty as Default>::default)
            }

            struct Bridge;

            impl Guest for Bridge {
                fn describe() -> wit::Manifest {
                    instance().describe().into()
                }

                fn mount(config: wit::Payload) -> Result<(), wit::PluginError> {
                    $crate::__set_default_caller_policy(instance().caller_policy());
                    instance()
                        .mount(PluginCtx, config.into())
                        .map_err(Into::into)
                }

                fn unmount() -> Result<(), wit::PluginError> {
                    instance().unmount(PluginCtx).map_err(Into::into)
                }

                fn invoke_service(
                    service: String,
                    method: String,
                    input: wit::Payload,
                ) -> Result<wit::Payload, wit::PluginError> {
                    instance()
                        .invoke_service(PluginCtx, &service, &method, input.into())
                        .map(Into::into)
                        .map_err(Into::into)
                }

                fn on_event(topic: String, data: wit::Payload) -> Result<(), wit::PluginError> {
                    instance()
                        .on_event(PluginCtx, &topic, data.into())
                        .map_err(Into::into)
                }

                fn on_intercept(
                    topic: String,
                    data: wit::Payload,
                ) -> Result<wit::InterceptOutcome, wit::PluginError> {
                    instance()
                        .on_intercept(PluginCtx, &topic, data.into())
                        .map(Into::into)
                        .map_err(Into::into)
                }
            }

            $crate::bindings::__export_wit_plugin!(Bridge with_types_in $crate::bindings);
        }
    };
}
