use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RepoMeta {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub url: String,
    pub public_key: String,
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
    pub sha256: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub source_url: String,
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
    pub generated_at: String,
    #[serde(default)]
    pub plugins: Vec<RepoPluginEntry>,
    pub signature: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct RepoSource {
    pub id: String,
    pub name: String,
    pub description: String,
    pub url: String,
    pub enabled: bool,
    pub public_key: String,
    pub fingerprint: String,
    pub last_synced_at: Option<String>,
    pub last_error: Option<String>,
    pub plugin_count: usize,
}

impl Default for RepoSource {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            description: String::new(),
            url: String::new(),
            enabled: true,
            public_key: String::new(),
            fingerprint: String::new(),
            last_synced_at: None,
            last_error: None,
            plugin_count: 0,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct RepoSettings {
    pub auto_update: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct InstalledRecord {
    pub plugin_id: String,
    pub version: String,
    pub repo_id: String,
    pub sha256: String,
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
    pub installed_version: Option<String>,
    pub status: CatalogStatus,
    pub persisted_wasm: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PluginReposStateRes {
    pub sources: Vec<RepoSource>,
    pub catalog: Vec<CatalogPlugin>,
    pub auto_update: bool,
    pub contracts_version: String,
    pub updates_available: usize,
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
}

#[derive(Debug, Deserialize)]
pub(crate) struct PluginIdReq {
    pub plugin_id: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct AutoUpdateReq {
    pub enabled: bool,
}
