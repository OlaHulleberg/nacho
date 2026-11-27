use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Unique identifier for a plugin (e.g. `"example.greeter"`).
pub type PluginId = String;

/// Opaque handle referencing a single registered effect inside an [`crate::ScopeId`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Handle(pub u64);

/// Static plugin metadata and Cordis spatial dependency declarations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub id: PluginId,
    pub version: String,
    /// Service keys this plugin intends to provide.
    pub provides: Vec<String>,
    /// Service keys that must be active before this plugin mounts.
    pub requires: Vec<String>,
}

/// Transport-neutral typed payload crossing service calls and event bus boundaries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Payload {
    pub content_type: String,
    pub body: Vec<u8>,
}

impl Payload {
    pub const JSON: &'static str = "application/json";
    pub const EMPTY: &'static str = "application/octet-stream";

    pub fn empty() -> Self {
        Self {
            content_type: Self::EMPTY.to_owned(),
            body: Vec::new(),
        }
    }

    pub fn json<T: Serialize>(value: &T) -> Result<Self, KernelError> {
        let body = serde_json::to_vec(value)
            .map_err(|e| KernelError::Serialization(e.to_string()))?;
        Ok(Self {
            content_type: Self::JSON.to_owned(),
            body,
        })
    }

    pub fn parse_json<T: for<'de> Deserialize<'de>>(&self) -> Result<T, KernelError> {
        serde_json::from_slice(&self.body)
            .map_err(|e| KernelError::Serialization(e.to_string()))
    }
}

/// Outcome returned by a waterfall event interceptor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InterceptOutcome {
    /// Continue passing this (possibly modified) payload through remaining interceptors and subscribers.
    Pass(Payload),
    /// Short-circuit the event waterfall and return this payload immediately without invoking remaining listeners.
    Halt(Payload),
}

/// Lifecycle state of a registered plugin in the kernel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PluginState {
    /// Waiting for one or more required services to become available.
    Pending { missing: Vec<String> },
    /// Mounted inside an active EffectScope.
    Active,
    /// Last mount attempt returned an error.
    Failed(String),
}

/// Errors produced by kernel operations or crossing plugin boundaries.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum KernelError {
    #[error("plugin '{0}' is already registered")]
    AlreadyRegistered(PluginId),

    #[error("plugin '{0}' not found")]
    PluginNotFound(PluginId),

    #[error("plugin id mismatch during reload: expected '{expected}', got '{actual}'")]
    PluginIdMismatch { expected: PluginId, actual: PluginId },

    #[error("service '{0}' is already provided by plugin '{1}'")]
    ServiceAlreadyProvided(String, PluginId),

    #[error("service '{0}' not found")]
    ServiceNotFound(String),

    #[error("scope {0} is no longer active")]
    ScopeDisposed(u64),

    #[error("no plugin loader configured on kernel")]
    NoLoader,

    #[error("loader error: {0}")]
    Loader(String),

    #[error("plugin error [{code}]: {message}")]
    Plugin { code: String, message: String },

    #[error("serialization error: {0}")]
    Serialization(String),
}

impl KernelError {
    pub fn plugin(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Plugin {
            code: code.into(),
            message: message.into(),
        }
    }
}
