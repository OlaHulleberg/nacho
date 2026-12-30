use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwarmMemberState {
    Waiting,
    Working,
    Stopped,
    Killed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmMember {
    pub name: String,
    pub session_id: String,
    pub is_coordinator: bool,
    pub added_by: String,
    pub state: SwarmMemberState,
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub runtime_id: Option<String>,
    pub brief: String,
    #[serde(default)]
    pub last_read_seq: u64,
    #[serde(default)]
    pub last_post_seq: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmMessage {
    pub seq: u64,
    pub board_id: String,
    pub author: String,
    pub body: String,
    #[serde(default)]
    pub mentions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmBoard {
    #[serde(default)]
    pub channel_id: String,
    #[serde(default = "crate::session::default_zone_id")]
    pub zone_id: String,
    pub board_id: String,
    pub title: String,
    pub coordinator_session_id: String,
    pub members: Vec<SwarmMember>,
    #[serde(default)]
    pub next_seq: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmTitleReq {
    pub session_id: String,
    pub title: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmAddReq {
    pub session_id: String,
    pub name: String,
    pub brief: String,
    #[serde(default)]
    pub n: Option<u32>,
    #[serde(default)]
    pub tasks: Vec<String>,
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub runtime_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmAddRes {
    pub board_id: String,
    pub spawned: Vec<SwarmMember>,
    pub message_seqs: Vec<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmPostReq {
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub board_id: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    pub body: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmPostRes {
    pub message: SwarmMessage,
    pub woken: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SwarmReadReq {
    #[serde(default)]
    pub full: bool,
    #[serde(default)]
    pub max_chars: Option<usize>,
    #[serde(default)]
    pub max_bytes: Option<usize>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub board_id: Option<String>,
    #[serde(default)]
    pub after_seq: u64,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub advance_cursor: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SwarmReadPage {
    pub returned: usize,
    pub has_more: bool,
    pub next_after_seq: Option<u64>,
    pub truncated: bool,
    pub truncated_strings: usize,
    pub omitted_chars: usize,
    pub bytes: usize,
    pub budget_bytes: Option<usize>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SwarmReadRes {
    #[serde(default)]
    pub page: SwarmReadPage,
    pub board: Option<SwarmBoard>,
    pub messages: Vec<SwarmMessage>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SwarmStatusReq {
    #[serde(default)]
    pub full: bool,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub board_id: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SwarmStatusRes {
    pub board: Option<SwarmBoard>,
    pub message_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmKillReq {
    pub session_id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmKillRes {
    pub board_id: String,
    pub name: String,
    pub killed: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ListSwarmsRes {
    pub boards: Vec<SwarmBoard>,
}
