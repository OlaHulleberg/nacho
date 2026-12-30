use crate::exec::{ComputeTier, ExecBackendHint};
use crate::llm::{ChatMessage, ModelConfig};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentEngineDescriptor {
    pub id: String,
    pub label: String,
    pub icon: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum LoopPhase {
    Idle,
    PendingModel,
    PendingExec {
        call_id: String,
        code: String,
        language: String,
        backend: ExecBackendHint,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        compute_tier: Option<ComputeTier>,
    },
    PendingExternal {
        service: String,
    },
    PendingApproval {
        call_id: String,
        request_id: String,
    },
    Completed {
        answer: String,
    },
    Failed {
        error: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoopCheckpoint {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop: Option<TurnStop>,
    pub session_id: String,
    pub turn_id: u64,
    pub step: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_model_step: Option<u32>,
    pub max_steps: u32,
    pub phase: LoopPhase,
    pub messages: Vec<ChatMessage>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub drop_on_compaction_indices: Vec<usize>,
    pub model_config: ModelConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_vision: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_audio: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_usage: Option<PromptUsage>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptUsage {
    pub prompt_tokens: u32,
    pub message_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationSource {
    pub id: String,
    pub name: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSource {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunTurnReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_notice: Option<crate::channels::ChannelNoticeSource>,
    #[serde(default)]
    pub queue_if_busy: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation: Option<AutomationSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentSource>,
    pub session_id: String,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<crate::llm::ImageAttachment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audio: Vec<crate::llm::AudioAttachment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<crate::file_store::AttachmentRef>,
    pub model_config: ModelConfig,
    #[serde(default = "default_max_steps")]
    pub max_steps: u32,
    #[serde(default)]
    pub step_budget: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_vision: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_audio: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u32>,
}

fn default_max_steps() -> u32 {
    12
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemPromptSection {
    pub id: String,
    #[serde(default)]
    pub priority: i32,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemPromptPayload {
    pub session_id: String,
    pub base: String,
    #[serde(default)]
    pub sections: Vec<SystemPromptSection>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreModelContinuation {
    #[default]
    FollowUp,
    ContextOnly,
}

fn is_follow_up(value: &PreModelContinuation) -> bool {
    *value == PreModelContinuation::FollowUp
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreModelMessage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation: Option<AutomationSource>,
    pub content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<crate::llm::ImageAttachment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audio: Vec<crate::llm::AudioAttachment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<crate::file_store::AttachmentRef>,
    #[serde(default = "default_true")]
    pub visible: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub expire_on_compact: bool,
    #[serde(default, skip_serializing_if = "is_follow_up")]
    pub continuation: PreModelContinuation,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelNotices {
    pub session_id: String,
    #[serde(default)]
    pub notices: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreModelPayload {
    pub session_id: String,
    pub turn_id: u64,
    pub step: u32,
    #[serde(default)]
    pub messages: Vec<PreModelMessage>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SteerReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation: Option<AutomationSource>,
    pub session_id: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<crate::llm::ImageAttachment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audio: Vec<crate::llm::AudioAttachment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<crate::file_store::AttachmentRef>,
    #[serde(default = "default_true")]
    pub visible: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SteerRes {
    pub queued: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FollowUpMode {
    Steer,
    Queue,
    Hold,
    Interrupt,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FollowUpDelivery {
    #[default]
    Waiting,
    Sending,
    Declined,
    Unconfirmed,
}

impl FollowUpDelivery {
    pub fn is_waiting(&self) -> bool {
        *self == Self::Waiting
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FollowUpItem {
    pub id: String,
    pub mode: FollowUpMode,
    #[serde(default, skip_serializing_if = "FollowUpDelivery::is_waiting")]
    pub delivery: FollowUpDelivery,
    pub content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<crate::llm::ImageAttachment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audio: Vec<crate::llm::AudioAttachment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<crate::file_store::AttachmentRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FollowUpListReq {
    pub session_id: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FollowUpListRes {
    #[serde(default)]
    pub rev: u64,
    pub session_id: String,
    #[serde(default)]
    pub items: Vec<FollowUpItem>,
    #[serde(default)]
    pub paused: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum FollowUpOp {
    Add {
        #[serde(default)]
        id: Option<String>,
        mode: FollowUpMode,
        content: String,
        #[serde(default)]
        images: Vec<crate::llm::ImageAttachment>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        audio: Vec<crate::llm::AudioAttachment>,
        #[serde(default)]
        attachments: Vec<crate::file_store::AttachmentRef>,
    },
    Edit {
        id: String,
        content: String,
        #[serde(default)]
        images: Vec<crate::llm::ImageAttachment>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        audio: Vec<crate::llm::AudioAttachment>,
        #[serde(default)]
        attachments: Vec<crate::file_store::AttachmentRef>,
    },
    SetMode {
        id: String,
        mode: FollowUpMode,
    },
    Move {
        id: String,
        #[serde(default)]
        before_id: Option<String>,
    },
    Remove {
        id: String,
    },
    Take {
        id: String,
    },
    Clear,
    SetPaused {
        paused: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FollowUpApplyReq {
    pub session_id: String,
    pub op: FollowUpOp,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FollowUpApplyRes {
    #[serde(default)]
    pub rev: u64,
    #[serde(default)]
    pub started: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub already_dispatched: Option<bool>,
    pub session_id: String,
    pub items: Vec<FollowUpItem>,
    pub paused: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed: Option<FollowUpItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResumeReq {
    pub session_id: String,
    #[serde(default)]
    pub step_budget: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnRes {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop: Option<TurnStop>,
    pub session_id: String,
    pub turn_id: u64,
    pub step: u32,
    pub phase: LoopPhase,
    pub steps_executed: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompactReq {
    pub session_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClearReq {
    pub session_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClearRes {
    pub session_id: String,
    pub cleared: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactRes {
    pub session_id: String,
    pub compacted: bool,
    pub messages_before: u32,
    pub messages_after: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostCompactPayload {
    pub session_id: String,
    pub turn_id: u64,
    pub messages_before: u32,
    pub messages_after: u32,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreTurnPayload {
    pub session_id: String,
    pub turn_id: u64,
    pub model_config: ModelConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_loop_service: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abort_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalSteerReq {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answers: Option<std::collections::BTreeMap<String, String>>,
    pub turn_id: u64,
    pub id: String,
    pub prompt: String,
    #[serde(default)]
    pub images: Vec<crate::llm::ImageAttachment>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InputDelivery {
    pub session_id: String,
    pub turn_id: u64,
    pub id: String,
    pub delivered: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalTurnReq {
    pub session_id: String,
    pub turn_id: u64,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<crate::llm::ImageAttachment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audio: Vec<crate::llm::AudioAttachment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    #[serde(default)]
    pub fresh: bool,
    pub model_config: ModelConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnStop {
    pub reason: String,
    pub message: String,
    #[serde(default)]
    pub retryable: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExternalTurnRes {
    #[serde(default)]
    pub answer: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop: Option<TurnStop>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u32>,
}
