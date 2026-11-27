//! # nacho-kernel
//!
//! Pure Cordis microkernel for Nacho.
//!
//! Contains **zero** agent, LLM, tool, or UI logic — strictly:
//! - [`EffectScope`] & LIFO [`Handle`] disposables (temporal composability)
//! - [`Context`] (`fork`, `provide_service`, `call_service`, `subscribe`, `intercept`, `emit`)
//! - Reactive Dependency Injection (`provides` / `requires` reconciliation)
//! - Atomic plugin hot-swapping with rollback via [`Kernel`]

pub mod context;
pub mod kernel;
pub mod plugin;
pub mod scope;
pub mod types;

pub use context::Context;
pub use kernel::{Kernel, KernelStatus, PluginSnapshot};
pub use plugin::{BoxFuture, PluginInstance, PluginLoader};
pub use scope::ScopeId;
pub use types::{
    Handle, InterceptOutcome, KernelError, Manifest, Payload, PluginId, PluginState,
};
