use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub type PluginId = String;

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Caller {
    Host,
    Plugin(PluginId),
}

impl Caller {
    pub fn is_host(&self) -> bool {
        matches!(self, Self::Host)
    }

    pub fn plugin_id(&self) -> Option<&str> {
        match self {
            Self::Host => None,
            Self::Plugin(id) => Some(id.as_str()),
        }
    }
}

impl fmt::Display for Caller {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Host => f.write_str("host"),
            Self::Plugin(id) => write!(f, "plugin:{id}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CallerPolicy {
    #[default]
    AllowAll,
    AllowList {
        allow_host: bool,
        plugins: BTreeSet<PluginId>,
    },
}

impl CallerPolicy {
    pub fn allow_all() -> Self {
        Self::AllowAll
    }

    pub fn allow_list(
        allow_host: bool,
        plugins: impl IntoIterator<Item = impl Into<PluginId>>,
    ) -> Self {
        Self::AllowList {
            allow_host,
            plugins: plugins.into_iter().map(Into::into).collect(),
        }
    }

    pub fn allow_plugins(plugins: impl IntoIterator<Item = impl Into<PluginId>>) -> Self {
        Self::allow_list(false, plugins)
    }

    pub fn allow_host_and_plugins(
        plugins: impl IntoIterator<Item = impl Into<PluginId>>,
    ) -> Self {
        Self::allow_list(true, plugins)
    }

    pub fn host_only() -> Self {
        Self::AllowList {
            allow_host: true,
            plugins: BTreeSet::new(),
        }
    }

    pub fn allows(&self, caller: &Caller) -> bool {
        match self {
            Self::AllowAll => true,
            Self::AllowList {
                allow_host,
                plugins,
            } => match caller {
                Caller::Host => *allow_host,
                Caller::Plugin(id) => plugins.contains(id),
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Handle(pub u64);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub id: PluginId,
    pub version: String,
    pub provides: Vec<String>,
    pub requires: Vec<String>,
}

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InterceptOutcome {
    Pass(Payload),
    Halt(Payload),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PluginState {
    Pending { missing: Vec<String> },
    Active,
    Disabled,
    Failed(String),
}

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

    #[error("caller '{caller}' is not allowed to invoke service '{service}'")]
    AccessDenied { service: String, caller: Caller },

    #[error("scope {0} is no longer active")]
    ScopeDisposed(u64),

    #[error("no plugin loader configured on kernel")]
    NoLoader,

    #[error("loader error: {0}")]
    Loader(String),

    #[error("plugin error [{code}]: {message}")]
    Plugin { code: String, message: String },

    #[error("service call '{service}.{method}' timed out after {timeout_ms}ms")]
    CallTimeout {
        service: String,
        method: String,
        timeout_ms: u64,
    },

    #[error("plugin '{plugin}' overloaded handling '{service}.{method}'")]
    PluginOverloaded {
        plugin: PluginId,
        service: String,
        method: String,
    },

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
