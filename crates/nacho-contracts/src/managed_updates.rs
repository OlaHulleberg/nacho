use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateStatus {
    #[default]
    Unchecked,
    Current,
    Available,
    Updating,
    Failed,
    Pinned,
    Unavailable,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedUpdate {
    pub id: String,
    pub label: String,
    pub category: String,
    pub target: String,
    pub current_version: Option<String>,
    pub current_build_id: Option<String>,
    pub latest_version: Option<String>,
    pub latest_build_id: Option<String>,
    pub status: UpdateStatus,
    #[serde(default)]
    pub auto_update: bool,
    #[serde(default)]
    pub can_apply: bool,
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_auto_update: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_pause_phase: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_force_pause: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_cancel: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflicting_turns: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetManagedUpdatePolicyReq {
    pub id: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListManagedUpdatesReq {
    #[serde(default)]
    pub sidebar_only: bool,
    #[serde(default)]
    pub cached_only: bool,
}

pub type ListManagedUpdatesRes = Vec<ManagedUpdate>;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedUpdateReq {
    pub id: String,
    #[serde(default)]
    pub background: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ids: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManagedUpdateOutcome {
    #[default]
    Applied,
    UpToDate,
    DeferredBusy,
    Skipped,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedUpdateItemRes {
    pub id: String,
    pub ok: bool,
    #[serde(default)]
    pub outcome: ManagedUpdateOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedUpdateRes {
    pub ok: bool,
    #[serde(default)]
    pub outcome: ManagedUpdateOutcome,
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<ManagedUpdateItemRes>,
}
