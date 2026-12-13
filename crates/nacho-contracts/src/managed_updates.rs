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
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListManagedUpdatesReq {
    #[serde(default)]
    pub sidebar_only: bool,
    #[serde(default)]
    pub cached_only: bool,
}

pub type ListManagedUpdatesRes = Vec<ManagedUpdate>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedUpdateReq {
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedUpdateRes {
    pub ok: bool,
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedUpdateNotice {
    pub message: String,
    pub running: bool,
    pub warning: bool,
}
