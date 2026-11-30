use std::collections::BTreeSet;

use nacho_contracts::services;
use nacho_contracts::storage::{KvGetReq, KvGetRes, KvPutReq};
use serde::{Deserialize, Serialize};

use crate::host::{Host, HostError, call_json, call_void, encode};

const NAMESPACE: &str = "devtools";
const KEY: &str = "permissions";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PermissionScope {
    Inspect,
    LiveUi,
    PluginToggle,
    PluginInstall,
}

impl PermissionScope {
    pub(crate) const ALL: [Self; 4] = [
        Self::Inspect,
        Self::LiveUi,
        Self::PluginToggle,
        Self::PluginInstall,
    ];

    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Inspect => "inspect",
            Self::LiveUi => "live_ui",
            Self::PluginToggle => "plugin_toggle",
            Self::PluginInstall => "plugin_install",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Inspect => "Inspect & Docs",
            Self::LiveUi => "Live UI & Themes",
            Self::PluginToggle => "Toggle & Revert Plugins",
            Self::PluginInstall => "Build, Load & Install Plugins",
        }
    }

    pub(crate) fn description(self) -> &'static str {
        match self {
            Self::Inspect => "Read plugin status, UI tree, repos, and Nacho plugin documentation.",
            Self::LiveUi => "Apply live themes, layouts, and declarative UI surfaces without restarting.",
            Self::PluginToggle => "Enable, disable, or revert installed plugins at runtime.",
            Self::PluginInstall => "Scaffold, hot-load, reload, unload, and install WASM plugins.",
        }
    }

    pub(crate) fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "inspect" => Some(Self::Inspect),
            "live_ui" => Some(Self::LiveUi),
            "plugin_toggle" => Some(Self::PluginToggle),
            "plugin_install" => Some(Self::PluginInstall),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct PermissionPolicy {
    pub disabled_scopes: BTreeSet<String>,
}

impl PermissionPolicy {
    pub(crate) fn allows(&self, scope: PermissionScope) -> bool {
        !self.disabled_scopes.contains(scope.id())
    }

    pub(crate) fn set(&mut self, scope: PermissionScope, enabled: bool) {
        if enabled {
            self.disabled_scopes.remove(scope.id());
        } else {
            self.disabled_scopes.insert(scope.id().to_owned());
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ScopeStatus {
    pub id: String,
    pub label: String,
    pub description: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PermissionsRes {
    pub scopes: Vec<ScopeStatus>,
}

pub(crate) async fn load<H: Host>(host: &H) -> PermissionPolicy {
    let req = KvGetReq {
        namespace: NAMESPACE.to_owned(),
        key: KEY.to_owned(),
    };
    call_json::<_, _, KvGetRes>(host, services::STORAGE, "kv_get", &req)
        .await
        .ok()
        .and_then(|res| res.value)
        .and_then(|val| serde_json::from_value(val).ok())
        .unwrap_or_default()
}

pub(crate) async fn save<H: Host>(
    host: &H,
    policy: &PermissionPolicy,
) -> Result<(), HostError> {
    let req = KvPutReq {
        namespace: NAMESPACE.to_owned(),
        key: KEY.to_owned(),
        value: encode(policy)?,
    };
    call_void(host, services::STORAGE, "kv_put", &req).await
}

pub(crate) fn snapshot(policy: &PermissionPolicy) -> PermissionsRes {
    let scopes = PermissionScope::ALL
        .iter()
        .map(|scope| ScopeStatus {
            id: scope.id().to_owned(),
            label: scope.label().to_owned(),
            description: scope.description().to_owned(),
            enabled: policy.allows(*scope),
        })
        .collect();
    PermissionsRes { scopes }
}
