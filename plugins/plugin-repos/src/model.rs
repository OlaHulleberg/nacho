use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::manifest::{OFFICIAL_PUBLIC_KEY, OFFICIAL_REPO_ID};
use crate::repo_url;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RepoAuthScope {
    Index,
    #[default]
    Artifacts,
    All,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum RepoAuthMethod {
    OAuthDevice {
        label: String,
        #[serde(default)]
        icon: Option<String>,
        device_authorization_endpoint: String,
        token_endpoint: String,
        client_id: String,
        #[serde(default)]
        scopes: Vec<String>,
    },
    OAuthPkce {
        label: String,
        #[serde(default)]
        icon: Option<String>,
        #[serde(default)]
        issuer: String,
        #[serde(default)]
        authorization_endpoint: String,
        #[serde(default)]
        token_endpoint: String,
        #[serde(default)]
        registration_endpoint: Option<String>,
        #[serde(default)]
        client_id: String,
        #[serde(default)]
        scopes: Vec<String>,
    },
    AccountProvider {
        label: String,
        #[serde(default)]
        icon: Option<String>,
        account_id: String,
        #[serde(default)]
        scopes: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct RepoAuthConfig {
    pub required_for: RepoAuthScope,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_hosts: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub methods: Vec<RepoAuthMethod>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum RepoAuthState {
    #[default]
    None,
    SignedOut,
    PendingDevice {
        method_label: String,
        user_code: String,
        verification_uri: String,
        #[serde(default)]
        verification_uri_complete: Option<String>,
    },
    SignedIn {
        method_label: String,
        #[serde(default)]
        identity: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StoredAuthToken {
    pub scheme: String,
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub token_endpoint: Option<String>,
    #[serde(default)]
    pub client_id: Option<String>,
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
    pub method_label: String,
    #[serde(default)]
    pub identity: Option<String>,
    #[serde(default)]
    pub account_service: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PendingDeviceAuth {
    pub method_label: String,
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    #[serde(default)]
    pub verification_uri_complete: Option<String>,
    pub token_endpoint: String,
    pub client_id: String,
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RepoMeta {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub owner: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub public_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<RepoAuthConfig>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RepoPluginEntry {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub provides: Vec<String>,
    #[serde(default)]
    pub requires: Vec<String>,
    #[serde(default)]
    pub min_contracts_version: String,
    pub wasm_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_wasm_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_accept: Option<String>,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub source_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RepoIndexPayload {
    pub format_version: u32,
    pub repo: RepoMeta,
    pub generated_at: String,
    #[serde(default)]
    pub plugins: Vec<RepoPluginEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SignedRepoIndex {
    pub format_version: u32,
    pub repo: RepoMeta,
    #[serde(default)]
    pub generated_at: String,
    #[serde(default)]
    pub plugins: Vec<RepoPluginEntry>,
    #[serde(default)]
    pub signature: String,
}

impl SignedRepoIndex {
    pub fn is_unsigned(&self) -> bool {
        self.repo.public_key.trim().is_empty() && self.signature.trim().is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct RepoSource {
    pub id: String,
    pub name: String,
    pub owner: String,
    pub description: String,
    pub url: String,
    pub enabled: bool,
    pub public_key: String,
    pub fingerprint: String,
    pub verified_at_secs: Option<u64>,
    pub last_synced_at: Option<String>,
    pub last_error: Option<String>,
    pub plugin_count: usize,
    pub auth: Option<RepoAuthConfig>,
    pub auth_state: RepoAuthState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag_public_key: Option<String>,
}

impl RepoSource {
    pub fn pinned_key(&self) -> Option<&str> {
        let stored = self.public_key.trim();
        if !stored.is_empty() {
            return Some(stored);
        }
        if self.id == OFFICIAL_REPO_ID {
            return Some(OFFICIAL_PUBLIC_KEY);
        }
        repo_url::official_key(&self.url)
    }

    pub fn expected_fingerprint(&self) -> Option<&str> {
        let stored = self.fingerprint.trim();
        (self.pinned_key().is_none() && !stored.is_empty()).then_some(stored)
    }

    pub fn is_unpinned(&self) -> bool {
        self.pinned_key().is_none() && self.expected_fingerprint().is_none()
    }

    pub fn is_direct_artifact(&self, entry: &RepoPluginEntry) -> bool {
        self.is_unpinned()
            && repo_url::is_direct_wasm_url(&self.url)
            && entry.wasm_url == self.url
    }
}

impl Default for RepoSource {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            owner: String::new(),
            description: String::new(),
            url: String::new(),
            enabled: true,
            public_key: String::new(),
            fingerprint: String::new(),
            verified_at_secs: None,
            last_synced_at: None,
            last_error: None,
            plugin_count: 0,
            auth: None,
            auth_state: RepoAuthState::None,
            etag: None,
            etag_url: None,
            etag_public_key: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct InstalledRecord {
    pub plugin_id: String,
    pub version: String,
    pub repo_id: String,
    #[serde(default)]
    pub repo_public_key: String,
    pub sha256: String,
}

impl InstalledRecord {
    pub fn matches_source(&self, source: &RepoSource) -> bool {
        self.repo_id == source.id
            && (self.repo_public_key.is_empty()
                || self
                    .repo_public_key
                    .eq_ignore_ascii_case(&source.public_key))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CatalogStatus {
    Available,
    Installed,
    UpdateAvailable,
    Incompatible,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CatalogPlugin {
    pub id: String,
    pub name: String,
    pub version: String,
    pub summary: String,
    pub category: String,
    pub provides: Vec<String>,
    pub requires: Vec<String>,
    pub min_contracts_version: String,
    pub wasm_url: String,
    pub sha256: String,
    pub size_bytes: u64,
    pub source_url: String,
    pub repo_id: String,
    pub repo_name: String,
    #[serde(default)]
    pub repo_owner: String,
    pub installed_version: Option<String>,
    pub status: CatalogStatus,
    pub persisted_wasm: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PluginReposStateRes {
    pub action_plugin: String,
    pub syncing: Vec<String>,
    pub add_error: Option<String>,
    pub sources: Vec<RepoSource>,
    pub catalog: Vec<CatalogPlugin>,
    #[serde(default)]
    pub deferred: bool,
    #[serde(default)]
    pub updated: BTreeMap<String, String>,
    pub contracts_version: String,
    pub updates_available: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub updating_plugins: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_progress: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_summary: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct AddRepoReq {
    pub url: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub fingerprint: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct RepoIdReq {
    pub repo_id: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct ToggleRepoReq {
    pub repo_id: String,
    pub enabled: bool,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct RefreshReposReq {
    #[serde(default)]
    pub repo_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct InstallPluginReq {
    pub plugin_id: String,
    #[serde(default)]
    pub repo_id: Option<String>,
    #[serde(default)]
    pub skip_reconcile: bool,
}

#[derive(Debug, Deserialize)]
pub(crate) struct InstallPluginsReq {
    #[serde(default)]
    pub plugins: Vec<InstallPluginReq>,
}

#[derive(Debug, Default, Serialize)]
pub(crate) struct InstallPluginsRes {
    pub installed: Vec<String>,
    pub failed: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct PluginIdReq {
    pub plugin_id: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct StartAuthReq {
    pub repo_id: String,
    #[serde(default)]
    pub method_index: usize,
}
