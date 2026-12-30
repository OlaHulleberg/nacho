use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionKind {
    #[default]
    Thread,
    Fork,
    Subagent,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TitleSource {
    #[default]
    Seed,
    Auto,
    Manual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TitlePhase {
    Generating,
    Applied,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TitleActivity {
    pub token: String,
    pub phase: TitlePhase,
    pub original_title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_title: Option<String>,
    pub expires_at_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TitleActivityRes {
    pub sessions: std::collections::BTreeMap<String, TitleActivity>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionMeta {
    #[serde(default = "crate::session::default_zone_id")]
    pub zone_id: String,
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub title_source: TitleSource,
    pub parent_session_id: Option<String>,
    pub forked_from_seq: Option<u64>,
    #[serde(default)]
    pub kind: SessionKind,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub created_at_ms: u64,
    #[serde(default)]
    pub updated_at_ms: u64,
}

impl SessionMeta {
    pub fn is_subagent(&self) -> bool {
        self.kind == SessionKind::Subagent
            || (self.parent_session_id.is_some()
                && self.forked_from_seq.is_none()
                && self.kind == SessionKind::Thread)
    }

    pub fn sort_timestamp_ms(&self) -> u64 {
        self.updated_at_ms.max(self.created_at_ms)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionEvent {
    pub seq: u64,
    pub session_id: String,
    pub kind: String,
    pub payload: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateSessionReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone_id: Option<String>,
    pub id: String,
    #[serde(default)]
    pub title: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateChildSessionReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone_id: Option<String>,
    pub id: String,
    #[serde(default)]
    pub title: String,
    pub parent_session_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeleteSessionReq {
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetArchivedReq {
    pub id: String,
    pub archived: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetTitleReq {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub source: TitleSource,
    #[serde(default)]
    pub only_if_not_manual: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_title: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetTitleRes {
    pub updated: bool,
    pub session: Option<SessionMeta>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetSessionReq {
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetSessionRes {
    pub session: Option<SessionMeta>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppendEventReq {
    pub session_id: String,
    pub kind: String,
    pub payload: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetEventsReq {
    pub session_id: String,
    #[serde(default)]
    pub after_seq: u64,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetEventsQuery {
    #[serde(flatten)]
    pub req: GetEventsReq,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_seq: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetEventsRes {
    pub events: Vec<SessionEvent>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForkSessionReq {
    pub source_session_id: String,
    pub new_session_id: String,
    #[serde(default)]
    pub title: String,
    pub up_to_seq: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListSessionsRes {
    pub sessions: Vec<SessionMeta>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckpointGetReq {
    pub session_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckpointGetRes {
    pub checkpoint: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckpointSaveReq {
    pub session_id: String,
    pub checkpoint: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteEventReq {
    #[serde(default)]
    pub live: bool,
    pub source: String,
    pub session_id: String,
    pub event: Option<SessionEvent>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteEventBatchReq {
    pub source: String,
    pub session_id: String,
    pub events: Vec<SessionEvent>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteEventPage {
    pub events: Vec<SessionEvent>,
    #[serde(default)]
    pub children: Vec<SessionMeta>,
    #[serde(default)]
    pub has_more: bool,
}

pub const SESSION_EVENT_SYNC_NAMESPACE: &str = "session_event_sync";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionEventSyncPhase {
    #[default]
    Ready,
    Fetching,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SessionEventSync {
    pub session_id: String,
    #[serde(default)]
    pub head_seq: u64,
    #[serde(default)]
    pub floor_seq: u64,
    #[serde(default)]
    pub phase: SessionEventSyncPhase,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionHydrateBeforeReq {
    pub session_id: String,
    pub before_seq: u64,
    #[serde(default)]
    pub target_visible: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionHydrateBeforeRes {
    pub hydrated: bool,
    pub floor_seq: u64,
    pub head_seq: u64,
}

pub const ROOT_ZONE_ID: &str = crate::permissions::ROOT_ZONE_ID;

pub fn default_zone_id() -> String {
    ROOT_ZONE_ID.to_owned()
}
