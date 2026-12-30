use serde::{Deserialize, Serialize};
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ChannelKind {
    #[default]
    Public,
    Private,
    Direct,
    Swarm,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ChannelRole {
    Owner,
    Admin,
    Moderator,
    #[default]
    Member,
    Guest,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MemberState {
    Invited,
    #[default]
    Joined,
    Left,
    Banned,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NotifyMode {
    All,
    #[default]
    Mentions,
    Muted,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PostPolicy {
    #[default]
    Open,
    Restricted,
    AnnounceOnly,
}
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default)]
pub struct Channel {
    pub id: String,
    pub zone_id: String,
    pub kind: ChannelKind,
    pub name: String,
    pub topic: String,
    pub post_policy: PostPolicy,
    pub created_by: String,
    pub created_at_ms: u64,
    pub next_seq: u64,
    pub archived: bool,
    pub external_ref: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default)]
pub struct ChannelMember {
    pub channel_id: String,
    pub principal_id: String,
    pub handle: Option<String>,
    pub display_name: Option<String>,
    pub role: ChannelRole,
    pub state: MemberState,
    pub notify_mode: NotifyMode,
    pub last_read_seq: u64,
    pub last_post_seq: Option<u64>,
    pub joined_at_ms: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default)]
pub struct ChannelMessage {
    pub seq: u64,
    pub channel_id: String,
    pub author_id: String,
    pub author_label: Option<String>,
    pub body: String,
    pub mentions: Vec<String>,
    pub mention_all: bool,
    pub idempotency_key: Option<String>,
    pub reply_to_seq: Option<u64>,
    pub created_at_ms: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default)]
pub struct ChannelNoticeSource {
    pub channel_id: String,
    pub kind: ChannelKind,
    pub title: String,
    pub unread_count: u64,
    pub sender_id: Option<String>,
    pub sender_label: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default)]
pub struct ChannelPage {
    pub after_seq: u64,
    pub limit: Option<usize>,
}
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default)]
pub struct ChannelSummary {
    pub channel: Channel,
    pub membership: Option<ChannelMember>,
    pub unread_count: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default)]
pub struct ChannelListReq {
    pub zone_id: Option<String>,
    pub kind: Option<ChannelKind>,
}
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default)]
pub struct ChannelListRes {
    pub channels: Vec<ChannelSummary>,
}
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default)]
pub struct ChannelReadReq {
    pub max_bytes: Option<usize>,
    pub max_chars: Option<usize>,
    pub channel_id: String,
    pub after_seq: u64,
    pub limit: Option<usize>,
    pub advance_cursor: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default)]
pub struct ChannelReadRes {
    pub bytes: usize,
    pub omitted_chars: usize,
    pub truncated_strings: usize,
    pub channel: Channel,
    pub members: Vec<ChannelMember>,
    pub messages: Vec<ChannelMessage>,
    pub has_more: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default)]
pub struct ChannelInboxReq {
    pub expected_page: Option<Vec<(String, u64)>>,
    pub zone_id: Option<String>,
    pub kind: Option<ChannelKind>,
    pub limit: Option<usize>,
    pub advance_cursor: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default)]
pub struct ChannelInboxRes {
    pub entries: Vec<InboxEntry>,
    pub remaining: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default)]
pub struct InboxEntry {
    pub kind: ChannelKind,
    pub message: ChannelMessage,
}
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default)]
pub struct ChannelDmReq {
    pub principal_id: String,
    pub body: String,
    pub idempotency_key: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default)]
pub struct ChannelPostReq {
    pub channel_id: String,
    pub body: String,
    pub idempotency_key: Option<String>,
    pub reply_to_seq: Option<u64>,
}
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default)]
pub struct ChannelPostRes {
    pub message: ChannelMessage,
    pub woken: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default)]
pub struct ChannelCreateReq {
    pub zone_id: Option<String>,
    pub kind: ChannelKind,
    pub name: String,
    pub topic: String,
    pub post_policy: PostPolicy,
    pub external_ref: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default)]
pub struct ChannelJoinReq {
    pub channel_id: String,
    pub handle: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default)]
pub struct ChannelLeaveReq {
    pub channel_id: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default)]
pub struct ChannelInviteReq {
    pub channel_id: String,
    pub principal_id: String,
    pub handle: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelManageReq {
    pub channel_id: String,
    #[serde(flatten)]
    pub action: ChannelManageAction,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ChannelManageAction {
    Rename {
        name: String,
    },
    SetTopic {
        topic: String,
    },
    SetPostPolicy {
        post_policy: PostPolicy,
    },
    SetArchived {
        archived: bool,
    },
    SetMemberRole {
        principal_id: String,
        role: ChannelRole,
    },
    SetMemberState {
        principal_id: String,
        state: MemberState,
    },
    SetNotifyMode {
        notify_mode: NotifyMode,
    },
}
pub fn channel_permission(method: &str) -> &'static str {
    match method {
        "dm" => "channels.dm",
        "post" | "import_swarm" => "channels.post",
        "create" => "channels.create",
        "invite" | "manage" => "channels.manage",
        _ => "channels.read",
    }
}
