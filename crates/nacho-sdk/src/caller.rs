use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Caller {
    Host,
    Plugin(String),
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
        plugins: BTreeSet<String>,
    },
}

impl CallerPolicy {
    pub fn allow_all() -> Self {
        Self::AllowAll
    }

    pub fn allow_list(
        allow_host: bool,
        plugins: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self::AllowList {
            allow_host,
            plugins: plugins.into_iter().map(Into::into).collect(),
        }
    }

    pub fn allow_plugins(plugins: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::allow_list(false, plugins)
    }

    pub fn allow_host_and_plugins(
        plugins: impl IntoIterator<Item = impl Into<String>>,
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
