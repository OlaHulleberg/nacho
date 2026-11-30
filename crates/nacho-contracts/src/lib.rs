use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub const CONTRACTS_VERSION: &str = env!("CARGO_PKG_VERSION");

pub mod services {
    pub const STORAGE: &str = "service.storage";
    pub const HTTP: &str = "service.http";
    pub const SESSION: &str = "service.session";
    pub const LLM: &str = "service.llm";
    pub const WORKSPACE: &str = "service.workspace";
    pub const EXEC: &str = "service.exec";
    pub const CODEMODE: &str = "service.codemode";
    pub const LOOP: &str = "service.loop";
    pub const RPC: &str = "service.rpc";
    pub const UI: &str = "service.ui";
    pub const KERNEL_CONTROL: &str = "service.kernel_control";
    pub const RUNTIMES: &str = "service.runtimes";
    pub const ACCOUNTS: &str = "service.accounts";
    pub const ENV: &str = "service.env";
    pub const PROVIDERS: &str = "service.providers";
    pub const MODEL_CATALOG: &str = "service.model_catalog";
    pub const PROJECTS: &str = "service.projects";
    pub const TOOLS: &str = "service.tools";
    pub const ORCHESTRATION: &str = "service.orchestration";
    pub const SWARM: &str = "service.swarm";
    pub const GITHUB: &str = "service.github";
    pub const FS_LOCAL: &str = "service.fs_local";
    pub const SHELL_LOCAL: &str = "service.shell_local";
    pub const GIT_LOCAL: &str = "service.git_local";
    pub const PLUGIN_REPOS: &str = "service.plugin_repos";
    pub const BROWSER_AUTH: &str = "service.browser_auth";
    pub const DEVTOOLS: &str = "service.devtools";
    pub const TIMER: &str = "service.timer";
}

pub mod topics {
    pub const SESSION_EVENT: &str = "session.event";
    pub const AGENT_STEP: &str = "agent.step";
    pub const AGENT_THINKING: &str = "agent.thinking";
    pub const AGENT_DELTA: &str = "agent.delta";
    pub const AGENT_TOOL_CALL: &str = "agent.tool_call";
    pub const AGENT_TOOL_RESULT: &str = "agent.tool_result";
    pub const EXEC_OUTPUT: &str = "exec.output";
    pub const AGENT_DONE: &str = "agent.done";
    pub const AGENT_CANCELLED: &str = "agent.cancelled";
    pub const UI_UPDATED: &str = "ui.updated";
    pub const ORCHESTRATION_UPDATED: &str = "orchestration.updated";
    pub const SWARM_UPDATED: &str = "swarm.updated";
    pub const GITHUB_UPDATED: &str = "github.updated";
    pub const PLUGIN_DEACTIVATED: &str = "kernel.plugin.deactivated";
}

pub mod timer {
    use super::*;

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct ScheduleTimerReq {
        #[serde(default)]
        pub timer_id: Option<String>,
        pub delay_ms: u64,
        pub topic: String,
        #[serde(default)]
        pub payload: serde_json::Value,
        pub owner_plugin_id: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ScheduleTimerRes {
        pub timer_id: String,
        pub delay_ms: u64,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct CancelTimerReq {
        pub timer_id: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct CancelTimerRes {
        pub cancelled: bool,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct CancelOwnerTimersReq {
        pub owner_plugin_id: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct CancelOwnerTimersRes {
        pub cancelled: u32,
    }
}

pub mod storage {
    use super::*;

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct KvGetReq {
        pub namespace: String,
        pub key: String,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct KvGetRes {
        pub value: Option<serde_json::Value>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct KvPutReq {
        pub namespace: String,
        pub key: String,
        pub value: serde_json::Value,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct KvDeleteReq {
        pub namespace: String,
        pub key: String,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct KvListReq {
        pub namespace: String,
        #[serde(default)]
        pub prefix: String,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct KvEntry {
        pub key: String,
        pub value: serde_json::Value,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct KvListRes {
        pub entries: Vec<KvEntry>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct LogAppendReq {
        pub stream: String,
        pub data: serde_json::Value,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct LogAppendRes {
        pub seq: u64,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct LogReadReq {
        pub stream: String,
        #[serde(default)]
        pub after_seq: u64,
        pub limit: Option<usize>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct LogEntry {
        pub seq: u64,
        pub data: serde_json::Value,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct LogReadRes {
        pub entries: Vec<LogEntry>,
    }
}

pub mod http {
    use super::*;

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct HttpRequest {
        pub method: String,
        pub url: String,
        #[serde(default)]
        pub headers: BTreeMap<String, String>,
        #[serde(default)]
        pub body: Option<String>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct HttpResponse {
        pub status: u16,
        #[serde(default)]
        pub headers: BTreeMap<String, String>,
        pub body: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct SseMatchClause {
        pub pointer: String,
        pub equals: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    pub enum SseDeltaExtractor {
        Pointer {
            #[serde(default, skip_serializing_if = "Vec::is_empty")]
            matches: Vec<SseMatchClause>,
            pointer: String,
        },
        ArrayConcat {
            array_pointer: String,
            text_field: String,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            skip_true_field: Option<String>,
        },
    }

    impl SseDeltaExtractor {
        pub fn extract_line(&self, line: &str) -> Option<String> {
            let data = line.trim().strip_prefix("data:")?.trim();
            if data.is_empty() || data == "[DONE]" {
                return None;
            }
            let value: serde_json::Value = serde_json::from_str(data).ok()?;
            self.extract_value(&value)
        }

        pub fn extract_value(&self, value: &serde_json::Value) -> Option<String> {
            match self {
                Self::Pointer { matches, pointer } => {
                    for clause in matches {
                        if value.pointer(&clause.pointer).and_then(|v| v.as_str())
                            != Some(clause.equals.as_str())
                        {
                            return None;
                        }
                    }
                    value
                        .pointer(pointer)
                        .and_then(|v| v.as_str())
                        .filter(|text| !text.is_empty())
                        .map(str::to_owned)
                }
                Self::ArrayConcat {
                    array_pointer,
                    text_field,
                    skip_true_field,
                } => {
                    let items = value.pointer(array_pointer)?.as_array()?;
                    let text: String = items
                        .iter()
                        .filter(|item| {
                            skip_true_field.as_deref().is_none_or(|flag| {
                                item.get(flag).and_then(|v| v.as_bool()) != Some(true)
                            })
                        })
                        .filter_map(|item| item.get(text_field).and_then(|v| v.as_str()))
                        .collect();
                    if text.is_empty() { None } else { Some(text) }
                }
            }
        }
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct HttpStreamReq {
        pub method: String,
        pub url: String,
        #[serde(default)]
        pub headers: BTreeMap<String, String>,
        #[serde(default)]
        pub body: Option<String>,
        pub session_id: String,
        pub protocol: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub delta_extractor: Option<SseDeltaExtractor>,
    }
}

pub mod session {
    use super::*;

    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum SessionKind {
        #[default]
        Thread,
        Fork,
        Subagent,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct SessionMeta {
        pub id: String,
        pub title: String,
        pub parent_session_id: Option<String>,
        pub forked_from_seq: Option<u64>,
        #[serde(default)]
        pub kind: SessionKind,
    }

    impl SessionMeta {
        pub fn is_subagent(&self) -> bool {
            self.kind == SessionKind::Subagent
                || (self.parent_session_id.is_some()
                    && self.forked_from_seq.is_none()
                    && self.kind == SessionKind::Thread)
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
        pub id: String,
        #[serde(default)]
        pub title: String,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct CreateChildSessionReq {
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
}

pub mod llm {
    use super::*;

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ToolCall {
        pub id: String,
        pub name: String,
        pub arguments: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ImageAttachment {
        pub id: String,
        pub name: String,
        pub mime_type: String,
        pub size_bytes: u64,
        pub data_base64: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ChatMessage {
        pub role: String,
        #[serde(default)]
        pub content: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pub images: Vec<ImageAttachment>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pub tool_calls: Vec<ToolCall>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub tool_call_id: Option<String>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct ToolDef {
        pub name: String,
        pub description: String,
        pub parameters: serde_json::Value,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum ReasoningEffort {
        Off,
        Low,
        Medium,
        High,
        Extra,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct ModelConfig {
        pub provider: String,
        pub model: String,
        #[serde(default)]
        pub base_url: Option<String>,
        #[serde(default)]
        pub api_key: Option<String>,
        #[serde(default)]
        pub max_tokens: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reasoning_effort: Option<ReasoningEffort>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct CompleteReq {
        pub config: ModelConfig,
        pub messages: Vec<ChatMessage>,
        #[serde(default)]
        pub tools: Vec<ToolDef>,
        #[serde(default)]
        pub stream_session_id: Option<String>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct TokenUsage {
        pub prompt_tokens: u32,
        pub completion_tokens: u32,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct CompleteRes {
        pub content: String,
        #[serde(default)]
        pub tool_calls: Vec<ToolCall>,
        pub finish_reason: String,
        #[serde(default)]
        pub usage: Option<TokenUsage>,
    }
}

pub mod workspace {
    use super::*;

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct ReadFileReq {
        pub session_id: String,
        pub path: String,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct ReadFileRes {
        pub content: Option<String>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct WriteFileReq {
        pub session_id: String,
        pub path: String,
        pub content: String,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct DeleteFileReq {
        pub session_id: String,
        pub path: String,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct ListFilesReq {
        pub session_id: String,
        #[serde(default)]
        pub prefix: String,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct ListFilesRes {
        pub files: Vec<String>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct SnapshotReq {
        pub session_id: String,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct SnapshotRes {
        pub files: BTreeMap<String, String>,
    }
}

pub mod exec {
    use super::*;

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum ExecBackendHint {
        #[default]
        Auto,
        Isolate,
        Container,
        LocalWasm,
    }

    #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
    pub struct RepoHydration {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub remote_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub branch: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub commit: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub bundle_base64: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub patch: Option<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        pub untracked_files: BTreeMap<String, String>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct ExecRequest {
        pub session_id: String,
        pub code: String,
        #[serde(default = "default_language")]
        pub language: String,
        #[serde(default)]
        pub workspace_files: BTreeMap<String, String>,
        #[serde(default)]
        pub backend: ExecBackendHint,
        #[serde(default = "default_timeout_ms")]
        pub timeout_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub hydration: Option<RepoHydration>,
    }

    fn default_language() -> String {
        "js".to_owned()
    }

    fn default_timeout_ms() -> u64 {
        15_000
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct ExecResult {
        pub stdout: String,
        pub stderr: String,
        pub exit_code: i32,
        #[serde(default)]
        pub file_changes: BTreeMap<String, String>,
        #[serde(default)]
        pub deleted_files: Vec<String>,
        pub backend_used: String,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct ExecOutputChunk {
        pub session_id: String,
        pub stream: String,
        pub chunk: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub backend: Option<String>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct CodeModeRunReq {
        pub session_id: String,
        pub code: String,
        #[serde(default = "default_language")]
        pub language: String,
        #[serde(default)]
        pub backend: ExecBackendHint,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub timeout_ms: Option<u64>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct CodeModeRunRes {
        pub stdout: String,
        pub stderr: String,
        pub exit_code: i32,
        pub files_modified: Vec<String>,
        pub files_deleted: Vec<String>,
        pub backend_used: String,
    }
}

pub mod agent {
    use super::exec::ExecBackendHint;
    use super::llm::{ChatMessage, ModelConfig};
    use super::*;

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
        pub session_id: String,
        pub turn_id: u64,
        pub step: u32,
        pub max_steps: u32,
        pub phase: LoopPhase,
        pub messages: Vec<ChatMessage>,
        pub model_config: ModelConfig,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct RunTurnReq {
        pub session_id: String,
        pub prompt: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pub images: Vec<super::llm::ImageAttachment>,
        pub model_config: ModelConfig,
        #[serde(default = "default_max_steps")]
        pub max_steps: u32,
        #[serde(default)]
        pub step_budget: Option<u32>,
    }

    fn default_max_steps() -> u32 {
        12
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct ResumeReq {
        pub session_id: String,
        #[serde(default)]
        pub step_budget: Option<u32>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct TurnRes {
        pub session_id: String,
        pub turn_id: u64,
        pub step: u32,
        pub phase: LoopPhase,
        pub steps_executed: u32,
    }
}

pub mod protocol {
    use super::llm::ModelConfig;
    use super::*;

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct RpcRequest {
        pub jsonrpc: String,
        #[serde(default)]
        pub id: Option<serde_json::Value>,
        pub method: String,
        #[serde(default)]
        pub params: serde_json::Value,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct RpcError {
        pub code: i32,
        pub message: String,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct RpcResponse {
        pub jsonrpc: String,
        #[serde(default)]
        pub id: Option<serde_json::Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub result: Option<serde_json::Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub error: Option<RpcError>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct RpcNotification {
        pub jsonrpc: String,
        pub method: String,
        pub params: serde_json::Value,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct InitializeRes {
        pub protocol_version: String,
        pub agent_name: String,
        pub agent_version: String,
        pub capabilities: Vec<String>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct SessionPromptReq {
        pub session_id: String,
        pub prompt: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pub images: Vec<super::llm::ImageAttachment>,
        #[serde(default)]
        pub model_config: Option<ModelConfig>,
        #[serde(default)]
        pub max_steps: Option<u32>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct PluginLoadReq {
        pub wasm_base64: String,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct PluginReloadReq {
        pub plugin_id: String,
        pub wasm_base64: String,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct PluginUnloadReq {
        pub plugin_id: String,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct PluginToggleReq {
        pub plugin_id: String,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct PluginLoadFileReq {
        pub path: String,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct PluginRevertReq {
        pub plugin_id: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct PersistedPluginEntry {
        pub plugin_id: String,
        pub sha256: String,
        pub size_bytes: u64,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct PersistedPluginsRes {
        pub contracts_version: String,
        #[serde(default)]
        pub plugins: Vec<PersistedPluginEntry>,
    }
}

pub mod ui {
    use super::*;

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum UiTone {
        #[default]
        Default,
        Accent,
        Muted,
        Success,
        Warning,
        Danger,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum TextSize {
        Xs,
        #[default]
        Sm,
        Base,
        Lg,
        Xl,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum ButtonVariant {
        Primary,
        #[default]
        Secondary,
        Ghost,
        Icon,
        CompactIcon,
        CircleSend,
        CircleStop,
        Danger,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum SurfaceBg {
        #[default]
        Transparent,
        Canvas,
        Panel,
        Card,
        Hover,
        Code,
        Accent,
        AccentSoft,
        SuccessSoft,
        WarningSoft,
        DangerSoft,
        UserBubble,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum BorderSide {
        All,
        Top,
        Bottom,
        Left,
        Right,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum Align {
        Start,
        Center,
        End,
        Stretch,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum Justify {
        Start,
        Center,
        End,
        Between,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum Axis {
        #[default]
        Vertical,
        Horizontal,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum AnimationKind {
        FadeIn,
        SlideUp,
        SlideDown,
        SlideLeft,
        SlideRight,
        ScaleIn,
        Spin,
        Pulse,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum AnimationEasing {
        Linear,
        #[default]
        EaseOut,
        EaseInOut,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct AnimationSpec {
        pub kind: AnimationKind,
        pub duration_ms: u32,
        #[serde(default)]
        pub easing: AnimationEasing,
        #[serde(default)]
        pub repeat: bool,
        #[serde(default)]
        pub live: bool,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum WindowRegion {
        #[default]
        None,
        Drag,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum FontWeightSpec {
        #[default]
        Normal,
        Medium,
        Semibold,
        Bold,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
    pub struct NodeColors {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub bg: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub border: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub hover_bg: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub hover_border: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub hover_text: Option<String>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    pub enum ImageSourceSpec {
        Url { url: String },
        Asset { name: String },
        Base64 { mime_type: String, data_base64: String },
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum ImageFit {
        #[default]
        Contain,
        Cover,
        Fill,
        ScaleDown,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    pub enum PositionSpec {
        Relative,
        Absolute {
            #[serde(default, skip_serializing_if = "Option::is_none")]
            top: Option<i16>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            right: Option<i16>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            bottom: Option<i16>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            left: Option<i16>,
        },
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum OverflowMode {
        #[default]
        Auto,
        Visible,
        Hidden,
        ScrollX,
        ScrollY,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum ShadowSize {
        #[default]
        None,
        Sm,
        Md,
        Lg,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct DragSpec {
        pub channel: String,
        #[serde(default)]
        pub payload: serde_json::Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub preview_label: Option<String>,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct DropSpec {
        pub channel: String,
        pub service: String,
        #[serde(default)]
        pub plugin_id: String,
        pub action_id: String,
        #[serde(default)]
        pub payload: serde_json::Value,
    }

    #[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
    pub struct NodeStyle {
        #[serde(default)]
        pub axis: Axis,
        #[serde(default)]
        pub gap: Option<u16>,
        #[serde(default)]
        pub width: Option<u16>,
        #[serde(default)]
        pub max_width: Option<u16>,
        #[serde(default)]
        pub height: Option<u16>,
        #[serde(default)]
        pub max_height_pct: Option<u8>,
        #[serde(default)]
        pub padding_x: Option<u16>,
        #[serde(default)]
        pub padding_y: Option<u16>,
        #[serde(default)]
        pub flex_grow: Option<u8>,
        #[serde(default)]
        pub bg: Option<SurfaceBg>,
        #[serde(default)]
        pub border: Option<BorderSide>,
        #[serde(default)]
        pub radius: Option<u16>,
        #[serde(default)]
        pub align: Option<Align>,
        #[serde(default)]
        pub justify: Option<Justify>,
        #[serde(default)]
        pub animation: Option<AnimationSpec>,
        #[serde(default)]
        pub center_x: bool,
        #[serde(default)]
        pub full_height: bool,
        #[serde(default)]
        pub hover_group: Option<String>,
        #[serde(default)]
        pub reveal_on_hover_group: Option<String>,
        #[serde(default)]
        pub window_region: WindowRegion,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub colors: Option<NodeColors>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub position: Option<PositionSpec>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub overflow: Option<OverflowMode>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub z_index: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub opacity: Option<u8>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub shadow: Option<ShadowSize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub drag: Option<DragSpec>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub drop: Option<DropSpec>,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum MenuPlacement {
        #[default]
        Bottom,
        Top,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum DropdownTriggerStyle {
        #[default]
        Default,
        Profile,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum DiffLineKind {
        #[default]
        Context,
        Add,
        Remove,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct DiffLine {
        #[serde(default)]
        pub kind: DiffLineKind,
        #[serde(default)]
        pub line_no: Option<u32>,
        pub text: String,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum MenuDivider {
        #[default]
        None,
        Before,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct DropdownPin {
        #[serde(default)]
        pub pinned: bool,
        #[serde(default)]
        pub action_id: String,
        #[serde(default)]
        pub payload: serde_json::Value,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct DropdownItem {
        pub id: String,
        pub label: String,
        #[serde(default)]
        pub subtitle: Option<String>,
        #[serde(default)]
        pub icon: Option<String>,
        #[serde(default)]
        pub badge: Option<String>,
        #[serde(default)]
        pub group: Option<String>,
        #[serde(default)]
        pub group_icon: Option<String>,
        #[serde(default)]
        pub divider: MenuDivider,
        #[serde(default)]
        pub active: bool,
        #[serde(default)]
        pub disabled: bool,
        #[serde(default)]
        pub tone: UiTone,
        #[serde(default)]
        pub service: String,
        #[serde(default)]
        pub plugin_id: String,
        #[serde(default)]
        pub action_id: String,
        #[serde(default)]
        pub payload: serde_json::Value,
        #[serde(default)]
        pub pin: Option<DropdownPin>,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct DropdownSidePanel {
        pub title: String,
        #[serde(default)]
        pub subtitle: Option<String>,
        #[serde(default)]
        pub items: Vec<DropdownItem>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    pub enum UiSlot {
        WindowRoot,
        Named { name: String },
        Sidebar,
        TopBar,
        StatusBar,
        InspectorTab { title: String },
        TimelineCard { event_kind: String },
        ComposerAction,
        MainView,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum ScrollMode {
        #[default]
        Standard,
        VirtualizedTop,
        VirtualizedTail,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct UiActionTarget {
        pub service: String,
        #[serde(default)]
        pub plugin_id: String,
        pub action_id: String,
        #[serde(default)]
        pub payload: serde_json::Value,
    }

    fn default_split_ratio() -> u8 {
        50
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    #[serde(tag = "type", rename_all = "snake_case")]
    pub enum UiNode {
        Box {
            #[serde(default)]
            style: NodeStyle,
            #[serde(default)]
            children: Vec<UiNode>,
        },
        Clickable {
            id: String,
            #[serde(default)]
            style: NodeStyle,
            #[serde(default)]
            active: bool,
            #[serde(default)]
            service: String,
            #[serde(default)]
            plugin_id: String,
            action_id: String,
            #[serde(default)]
            payload: serde_json::Value,
            #[serde(default)]
            children: Vec<UiNode>,
            #[serde(default)]
            context_menu: Vec<DropdownItem>,
        },
        Scroll {
            id: String,
            #[serde(default)]
            style: NodeStyle,
            #[serde(default)]
            mode: ScrollMode,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            on_near_start: Option<UiActionTarget>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            on_near_end: Option<UiActionTarget>,
            #[serde(default)]
            children: Vec<UiNode>,
        },
        Overlay {
            id: String,
            #[serde(default)]
            dim_backdrop: bool,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            dismiss: Option<UiActionTarget>,
            #[serde(default)]
            children: Vec<UiNode>,
        },
        SplitPane {
            id: String,
            #[serde(default)]
            axis: Axis,
            #[serde(default = "default_split_ratio")]
            initial_ratio_pct: u8,
            #[serde(default)]
            min_first_px: u16,
            #[serde(default)]
            min_second_px: u16,
            first: Box<UiNode>,
            second: Box<UiNode>,
        },
        SlotRef {
            slot: String,
        },
        Spacer,
        Column {
            #[serde(default)]
            gap: u16,
            #[serde(default)]
            children: Vec<UiNode>,
        },
        Row {
            #[serde(default)]
            gap: u16,
            #[serde(default)]
            children: Vec<UiNode>,
        },
        Grid {
            columns: u8,
            #[serde(default)]
            gap: u16,
            #[serde(default)]
            children: Vec<UiNode>,
        },
        Spinner {
            #[serde(default)]
            label: Option<String>,
            #[serde(default)]
            size: Option<u16>,
        },
        Dropdown {
            id: String,
            label: String,
            #[serde(default)]
            subtitle: Option<String>,
            #[serde(default)]
            icon: Option<String>,
            #[serde(default)]
            avatar: Option<String>,
            #[serde(default)]
            status_tone: Option<UiTone>,
            #[serde(default)]
            variant: ButtonVariant,
            #[serde(default)]
            trigger_style: DropdownTriggerStyle,
            #[serde(default)]
            placement: MenuPlacement,
            #[serde(default)]
            menu_animation: Option<AnimationSpec>,
            #[serde(default)]
            items: Vec<DropdownItem>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            side_panel: Option<DropdownSidePanel>,
        },
        Card {
            #[serde(default)]
            title: Option<String>,
            #[serde(default)]
            tone: UiTone,
            #[serde(default)]
            children: Vec<UiNode>,
        },
        Text {
            value: String,
            #[serde(default)]
            tone: UiTone,
            #[serde(default)]
            bold: bool,
        },
        SelectableText {
            id: String,
            value: String,
            #[serde(default)]
            size: TextSize,
            #[serde(default)]
            tone: UiTone,
        },
        RichText {
            value: String,
            #[serde(default)]
            size: TextSize,
            #[serde(default)]
            tone: UiTone,
            #[serde(default)]
            bold: bool,
            #[serde(default)]
            mono: bool,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            color: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            size_px: Option<u16>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            weight: Option<FontWeightSpec>,
        },
        Markdown {
            id: String,
            content: String,
            #[serde(default)]
            stream_smooth: bool,
        },
        Icon {
            name: String,
            #[serde(default)]
            size: Option<u16>,
            #[serde(default)]
            tone: UiTone,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            color: Option<String>,
        },
        Image {
            id: String,
            source: ImageSourceSpec,
            #[serde(default)]
            width: Option<u16>,
            #[serde(default)]
            height: Option<u16>,
            #[serde(default)]
            radius: Option<u16>,
            #[serde(default)]
            fit: ImageFit,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            alt: Option<String>,
            #[serde(default)]
            lightbox: bool,
        },
        Avatar {
            asset: String,
            #[serde(default)]
            size: Option<u16>,
            #[serde(default)]
            rounded: Option<u16>,
        },
        StatusDot {
            #[serde(default)]
            tone: UiTone,
            #[serde(default)]
            size: Option<u16>,
        },
        Code {
            value: String,
            #[serde(default)]
            language: Option<String>,
        },
        DiffView {
            path: String,
            #[serde(default)]
            additions: u32,
            #[serde(default)]
            deletions: u32,
            #[serde(default)]
            lines: Vec<DiffLine>,
        },
        Badge {
            label: String,
            #[serde(default)]
            tone: UiTone,
        },
        Button {
            label: String,
            action_id: String,
            #[serde(default)]
            tone: UiTone,
            #[serde(default)]
            payload: serde_json::Value,
        },
        ActionButton {
            id: String,
            #[serde(default)]
            label: Option<String>,
            #[serde(default)]
            icon: Option<String>,
            #[serde(default)]
            tooltip: Option<String>,
            #[serde(default)]
            variant: ButtonVariant,
            #[serde(default)]
            service: String,
            #[serde(default)]
            plugin_id: String,
            action_id: String,
            #[serde(default)]
            payload: serde_json::Value,
            #[serde(default)]
            field_ids: Vec<String>,
            #[serde(default)]
            disabled: bool,
        },
        ListItem {
            id: String,
            #[serde(default)]
            icon: Option<String>,
            title: String,
            #[serde(default)]
            subtitle: Option<String>,
            #[serde(default)]
            trailing: Option<String>,
            #[serde(default)]
            badge: Option<String>,
            #[serde(default)]
            active: bool,
            #[serde(default)]
            service: String,
            #[serde(default)]
            plugin_id: String,
            action_id: String,
            #[serde(default)]
            payload: serde_json::Value,
        },
        ToggleSwitch {
            id: String,
            #[serde(default)]
            label: Option<String>,
            checked: bool,
            #[serde(default)]
            service: String,
            #[serde(default)]
            plugin_id: String,
            action_id: String,
            #[serde(default)]
            payload: serde_json::Value,
        },
        Collapsible {
            id: String,
            title: String,
            #[serde(default)]
            subtitle: Option<String>,
            #[serde(default)]
            trailing: Option<String>,
            #[serde(default)]
            icon: Option<String>,
            #[serde(default)]
            tone: UiTone,
            #[serde(default)]
            default_open: bool,
            #[serde(default)]
            live: bool,
            #[serde(default)]
            children: Vec<UiNode>,
        },
        TextInput {
            field_id: String,
            #[serde(default)]
            placeholder: String,
            #[serde(default)]
            value: String,
            #[serde(default)]
            icon: Option<String>,
            #[serde(default)]
            shortcut_hint: Option<String>,
            #[serde(default)]
            masked: bool,
            #[serde(default)]
            service: String,
            #[serde(default)]
            plugin_id: String,
            #[serde(default)]
            submit_action: Option<String>,
        },
        Composer {
            field_id: String,
            #[serde(default)]
            placeholder: String,
            #[serde(default)]
            service: String,
            #[serde(default)]
            plugin_id: String,
            action_id: String,
            #[serde(default)]
            supports_attachments: bool,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            attachment_hint: Option<String>,
            #[serde(default)]
            bottom_left: Vec<UiNode>,
            #[serde(default)]
            bottom_right: Vec<UiNode>,
        },
        ImageGallery {
            id: String,
            #[serde(default)]
            images: Vec<super::llm::ImageAttachment>,
            #[serde(default)]
            thumb_size: Option<u16>,
        },
        KeyValue {
            key: String,
            value: String,
        },
        Progress {
            value: u32,
            max: u32,
            #[serde(default)]
            label: Option<String>,
        },
        WindowControls,
        Divider,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
    pub struct ThemePatch {
        #[serde(default)]
        pub mode: Option<String>,
        #[serde(default)]
        pub canvas: Option<String>,
        #[serde(default)]
        pub surface: Option<String>,
        #[serde(default)]
        pub panel: Option<String>,
        #[serde(default)]
        pub hover: Option<String>,
        #[serde(default)]
        pub code_bg: Option<String>,
        #[serde(default)]
        pub user_bubble: Option<String>,
        #[serde(default)]
        pub border: Option<String>,
        #[serde(default)]
        pub text: Option<String>,
        #[serde(default)]
        pub muted: Option<String>,
        #[serde(default)]
        pub accent: Option<String>,
        #[serde(default)]
        pub success: Option<String>,
        #[serde(default)]
        pub warning: Option<String>,
        #[serde(default)]
        pub danger: Option<String>,
        #[serde(default)]
        pub radius: Option<u16>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
    pub struct LayoutPatch {
        #[serde(default)]
        pub show_sidebar: Option<bool>,
        #[serde(default)]
        pub show_inspector: Option<bool>,
        #[serde(default)]
        pub show_status_bar: Option<bool>,
        #[serde(default)]
        pub sidebar_width: Option<u16>,
        #[serde(default)]
        pub inspector_width: Option<u16>,
        #[serde(default)]
        pub replace_main_surface: Option<String>,
        #[serde(default)]
        pub use_system_titlebar: Option<bool>,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct UiSurface {
        pub id: String,
        pub plugin_id: String,
        pub service: String,
        pub slot: UiSlot,
        #[serde(default)]
        pub priority: i32,
        pub root: UiNode,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct RegisterUiProviderReq {
        pub id: String,
        pub plugin_id: String,
        pub service: String,
        pub slot: UiSlot,
        #[serde(default)]
        pub priority: i32,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    pub struct UiRenderReq {
        pub slot: Option<UiSlot>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct SetThemePatchReq {
        pub plugin_id: String,
        #[serde(default)]
        pub priority: i32,
        pub patch: ThemePatch,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct SetLayoutPatchReq {
        pub plugin_id: String,
        #[serde(default)]
        pub priority: i32,
        pub patch: LayoutPatch,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum KeybindingScope {
        Global,
        #[default]
        OutsideInputs,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct UiKeybinding {
        pub id: String,
        #[serde(default)]
        pub plugin_id: String,
        pub chord: String,
        #[serde(default)]
        pub scope: KeybindingScope,
        pub service: String,
        pub action_id: String,
        #[serde(default)]
        pub payload: serde_json::Value,
        #[serde(default)]
        pub priority: i32,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct RegisterKeybindingsReq {
        pub plugin_id: String,
        #[serde(default)]
        pub bindings: Vec<UiKeybinding>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct UnregisterPluginUiReq {
        pub plugin_id: String,
    }

    #[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
    pub struct UiSnapshot {
        #[serde(default)]
        pub root: Option<UiNode>,
        #[serde(default)]
        pub surfaces: Vec<UiSurface>,
        #[serde(default)]
        pub theme: ThemePatch,
        #[serde(default)]
        pub layout: LayoutPatch,
        #[serde(default)]
        pub keybindings: Vec<UiKeybinding>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct UiActionReq {
        pub surface_id: String,
        pub plugin_id: String,
        pub service: String,
        pub action_id: String,
        #[serde(default)]
        pub payload: serde_json::Value,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct UiActionRes {
        pub ok: bool,
        #[serde(default)]
        pub message: Option<String>,
        #[serde(default)]
        pub data: serde_json::Value,
    }
}

pub mod accounts {
    use super::*;

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum AccountStatus {
        #[default]
        SignedOut,
        SigningIn,
        SignedIn,
        Error,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct AccountProvider {
        pub id: String,
        pub plugin_id: String,
        pub service: String,
        pub label: String,
        pub icon: String,
        #[serde(default)]
        pub status: AccountStatus,
        #[serde(default)]
        pub identity: Option<String>,
        #[serde(default)]
        pub detail: Option<String>,
        #[serde(default)]
        pub sign_in_action: Option<String>,
        #[serde(default)]
        pub sign_out_action: Option<String>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct RegisterAccountReq {
        pub provider: AccountProvider,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct UnregisterAccountReq {
        pub id: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
    pub struct ListAccountsRes {
        #[serde(default)]
        pub accounts: Vec<AccountProvider>,
        #[serde(default)]
        pub primary_id: Option<String>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct AccountCredentialReq {
        pub host: String,
        #[serde(default)]
        pub scopes: Vec<String>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct AccountCredentialRes {
        pub scheme: String,
        pub token: String,
        #[serde(default)]
        pub allowed_hosts: Vec<String>,
        #[serde(default)]
        pub identity: Option<String>,
    }
}

pub mod browser_auth {
    use super::*;

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct OpenUrlReq {
        pub url: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct OpenUrlRes {
        pub opened: bool,
    }

    #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
    pub struct StartLoopbackReq {
        #[serde(default)]
        pub path: Option<String>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct StartLoopbackRes {
        pub callback_id: String,
        pub redirect_uri: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct AwaitLoopbackReq {
        pub callback_id: String,
        #[serde(default)]
        pub timeout_ms: Option<u64>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct AwaitLoopbackRes {
        #[serde(default)]
        pub params: BTreeMap<String, String>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct CancelLoopbackReq {
        pub callback_id: String,
    }
}

pub mod runtime {
    use super::*;

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum RuntimeReadiness {
        #[default]
        Ready,
        NeedsAuth,
        SettingUp,
        Error,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct RuntimeDeployResource {
        pub kind: String,
        pub name: String,
        pub spec: String,
        pub cost_estimate: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct RuntimeDeployPlan {
        pub title: String,
        pub summary: String,
        #[serde(default)]
        pub resources: Vec<RuntimeDeployResource>,
        #[serde(default)]
        pub cost_notes: Vec<String>,
        pub confirm_label: String,
        pub confirm_action: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub cancel_action: Option<String>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct RuntimeDeployedResource {
        pub kind: String,
        pub name: String,
        pub status: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub detail: Option<String>,
        #[serde(default)]
        pub tone: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
    pub struct RuntimeDeploymentInventory {
        pub runtime_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub account: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub endpoint: Option<String>,
        #[serde(default)]
        pub active_instances: u32,
        #[serde(default)]
        pub standby_instances: u32,
        #[serde(default)]
        pub total_instances: u32,
        #[serde(default)]
        pub resources: Vec<RuntimeDeployedResource>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub refresh_action: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub sleep_all_action: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub note: Option<String>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct RuntimeTarget {
        pub id: String,
        pub plugin_id: String,
        pub service: String,
        pub label: String,
        pub icon: String,
        pub description: String,
        #[serde(default)]
        pub priority: i32,
        #[serde(default)]
        pub readiness: RuntimeReadiness,
        #[serde(default)]
        pub status_detail: Option<String>,
        #[serde(default)]
        pub connect_action: Option<String>,
        #[serde(default)]
        pub connect_label: Option<String>,
        #[serde(default)]
        pub disconnect_action: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub deploy_plan: Option<RuntimeDeployPlan>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub inventory: Option<RuntimeDeploymentInventory>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct RegisterRuntimeReq {
        pub target: RuntimeTarget,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct UnregisterRuntimeReq {
        pub id: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
    pub struct ListRuntimesRes {
        #[serde(default)]
        pub runtimes: Vec<RuntimeTarget>,
        #[serde(default)]
        pub default_runtime_id: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct SetThreadRuntimeReq {
        pub session_id: String,
        pub runtime_id: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct GetThreadRuntimeReq {
        pub session_id: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ThreadRuntimeRes {
        pub session_id: String,
        pub runtime_id: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct SetDefaultRuntimeReq {
        pub runtime_id: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
    pub struct ListThreadRuntimesRes {
        #[serde(default)]
        pub assignments: BTreeMap<String, String>,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum ComputeState {
        #[default]
        None,
        IsolateOnly,
        Sleeping,
        Waking,
        Awake,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
    pub struct ComputeStatus {
        pub session_id: String,
        #[serde(default)]
        pub runtime_id: String,
        #[serde(default)]
        pub state: ComputeState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub tier: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub instance_size: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub detail: Option<String>,
        #[serde(default)]
        pub can_sleep: bool,
        #[serde(default)]
        pub can_pull_changes: bool,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ComputeSessionReq {
        pub session_id: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct RemoteGitDiffReq {
        pub session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub path: Option<String>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
    pub struct PullChangesRes {
        #[serde(default)]
        pub applied_files: Vec<String>,
        #[serde(default)]
        pub deleted_files: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub message: Option<String>,
    }
}

pub mod providers {
    use super::llm::{ModelConfig, ReasoningEffort};
    use super::*;

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum KeySource {
        #[default]
        Missing,
        Environment,
        Stored,
        NotRequired,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ProviderPreset {
        pub id: String,
        #[serde(default)]
        pub plugin_id: String,
        #[serde(default)]
        pub service: String,
        pub label: String,
        #[serde(default)]
        pub icon: Option<String>,
        pub protocol: String,
        pub default_base_url: String,
        #[serde(default)]
        pub requires_key: bool,
        pub env_var: Option<String>,
        pub models: Vec<String>,
        pub key_source: KeySource,
        #[serde(default)]
        pub base_url_override: Option<String>,
        #[serde(default)]
        pub masked_key: Option<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        pub model_reasoning_levels: BTreeMap<String, Vec<ReasoningEffort>>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        pub model_vision: BTreeMap<String, bool>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct RegisterProviderReq {
        pub preset: ProviderPreset,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct UnregisterProviderReq {
        pub id: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ProviderStateRes {
        pub providers: Vec<ProviderPreset>,
        pub active_provider_id: String,
        pub active_model: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub active_reasoning_effort: Option<ReasoningEffort>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pub active_reasoning_levels: Vec<ReasoningEffort>,
        #[serde(default)]
        pub active_supports_vision: bool,
        pub ready: bool,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct SaveProviderReq {
        pub provider_id: String,
        #[serde(default)]
        pub model: Option<String>,
        #[serde(default)]
        pub api_key: Option<String>,
        #[serde(default)]
        pub base_url: Option<String>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct SelectModelReq {
        pub provider_id: String,
        pub model: String,
        #[serde(default)]
        pub reasoning_effort: Option<ReasoningEffort>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct SetReasoningReq {
        #[serde(default)]
        pub reasoning_effort: Option<ReasoningEffort>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct TestProviderReq {
        pub provider_id: String,
        #[serde(default)]
        pub model: Option<String>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct TestProviderRes {
        pub ok: bool,
        pub message: String,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct ResolveModelRes {
        pub config: ModelConfig,
        pub provider_label: String,
        #[serde(default)]
        pub supports_vision: bool,
        pub ready: bool,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct DetectedEnvProvider {
        pub provider_id: String,
        pub env_var: String,
        pub masked_key: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
    pub struct DetectEnvRes {
        #[serde(default)]
        pub detected: Vec<DetectedEnvProvider>,
        #[serde(default)]
        pub cwd: Option<String>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ReadEnvKeyReq {
        pub env_var: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ReadEnvKeyRes {
        pub value: Option<String>,
    }
}

pub mod model_catalog {
    use super::*;

    #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ModelCapabilities {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub vision: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reasoning: Option<bool>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct CatalogProviderRef {
        pub id: String,
        #[serde(default)]
        pub base_url: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct CatalogLookupReq {
        pub provider_id: String,
        pub model: String,
        #[serde(default)]
        pub base_url: Option<String>,
    }

    #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
    pub struct CatalogLookupRes {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub capabilities: Option<ModelCapabilities>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct CatalogRefreshReq {
        #[serde(default)]
        pub providers: Vec<CatalogProviderRef>,
        #[serde(default)]
        pub force: bool,
    }

    #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
    pub struct CatalogRefreshRes {
        #[serde(default)]
        pub fetched: bool,
        #[serde(default)]
        pub provider_count: usize,
    }
}

pub mod projects {
    use super::ui::DiffLine;
    use super::*;

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ProjectInfo {
        pub id: String,
        pub name: String,
        pub root_path: String,
        #[serde(default)]
        pub git_branch: Option<String>,
        #[serde(default)]
        pub changed_count: u32,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
    pub struct ListProjectsRes {
        #[serde(default)]
        pub projects: Vec<ProjectInfo>,
        #[serde(default)]
        pub active_project_id: Option<String>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct AddProjectReq {
        pub path: String,
        #[serde(default)]
        pub name: Option<String>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct SelectProjectReq {
        pub project_id: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ProjectSessionReq {
        pub session_id: String,
        pub project_id: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct GetSessionProjectReq {
        pub session_id: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct SessionProjectRes {
        pub session_id: String,
        pub project: Option<ProjectInfo>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
    pub struct ListSessionProjectsRes {
        #[serde(default)]
        pub assignments: BTreeMap<String, String>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct LocalFsReadReq {
        pub root: String,
        pub path: String,
        #[serde(default)]
        pub start_line: Option<u32>,
        #[serde(default)]
        pub end_line: Option<u32>,
        #[serde(default)]
        pub full: bool,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct LocalFsReadRes {
        pub content: String,
        pub total_lines: u32,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct LocalFsWriteReq {
        pub root: String,
        pub path: String,
        pub content: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct LocalFsEditReq {
        pub root: String,
        pub path: String,
        pub old_text: String,
        pub new_text: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct LocalFsListReq {
        pub root: String,
        #[serde(default)]
        pub path: String,
        #[serde(default)]
        pub limit: Option<usize>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct LocalFileEntry {
        pub path: String,
        pub size_bytes: u64,
        pub is_dir: bool,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct LocalFsListRes {
        pub entries: Vec<LocalFileEntry>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct LocalFsSearchReq {
        pub root: String,
        pub query: String,
        #[serde(default)]
        pub path: String,
        #[serde(default)]
        pub limit: Option<usize>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct SearchHit {
        pub path: String,
        pub line_no: u32,
        pub line: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct LocalFsSearchRes {
        pub hits: Vec<SearchHit>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ShellRunReq {
        pub cwd: String,
        pub command: String,
        #[serde(default)]
        pub timeout_ms: Option<u64>,
        #[serde(default)]
        pub session_id: Option<String>,
        #[serde(default)]
        pub stdin: Option<String>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ShellCancelReq {
        pub session_id: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct SetSessionRootReq {
        pub session_id: String,
        #[serde(default)]
        pub root_path: Option<String>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct GitWorktreeAddReq {
        pub root: String,
        pub branch: String,
        pub path: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct GitWorktreeAddRes {
        pub path: String,
        pub branch: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct GitWorktreeRemoveReq {
        pub root: String,
        pub path: String,
        #[serde(default)]
        pub branch: Option<String>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ShellRunRes {
        pub stdout: String,
        pub stderr: String,
        pub exit_code: i32,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct GitStatusReq {
        pub root: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct GitChangedFile {
        pub path: String,
        pub status: String,
        pub additions: u32,
        pub deletions: u32,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
    pub struct GitStatusRes {
        pub is_repo: bool,
        #[serde(default)]
        pub branch: Option<String>,
        #[serde(default)]
        pub files: Vec<GitChangedFile>,
        #[serde(default)]
        pub total_additions: u32,
        #[serde(default)]
        pub total_deletions: u32,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct GitDiffReq {
        pub root: String,
        #[serde(default)]
        pub path: Option<String>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
    pub struct GitDiffRes {
        pub path: String,
        pub additions: u32,
        pub deletions: u32,
        pub lines: Vec<DiffLine>,
    }
}

pub mod tools {
    use super::llm::ToolDef;
    use super::*;

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct RegisterToolReq {
        pub plugin_id: String,
        pub service: String,
        pub def: ToolDef,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    pub struct ListToolsRes {
        pub tools: Vec<ToolDef>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct InvokeToolReq {
        pub session_id: String,
        pub tool_name: String,
        pub arguments: serde_json::Value,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct InvokeToolRes {
        pub ok: bool,
        pub summary: String,
        pub output: String,
        #[serde(default)]
        pub file_path: Option<String>,
        #[serde(default)]
        pub additions: u32,
        #[serde(default)]
        pub deletions: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub backend_used: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub exit_code: Option<i32>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct CancelTurnReq {
        pub session_id: String,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct TurnStatusReq {
        pub session_id: String,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    pub struct TurnStatusRes {
        pub session_id: String,
        pub running: bool,
        pub step: u32,
        #[serde(default)]
        pub detail: Option<String>,
    }
}

pub mod orchestration {
    use super::session::{SessionEvent, SessionMeta};
    use super::*;

    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum TaskRole {
        Implementation,
        Research,
        Review,
        Design,
        Test,
        #[default]
        General,
    }

    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum TaskMode {
        #[default]
        Async,
        Wait,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum WorkState {
        Working,
        WaitingForChildren,
        ResultAvailable,
        Cancelled,
        Failed,
    }

    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum ThreadSendMode {
        #[default]
        Auto,
        Queue,
        Restart,
    }

    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum WorkspaceIsolation {
        #[default]
        Shared,
        Worktree,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct DelegatedTask {
        pub task_id: String,
        pub parent_session_id: String,
        pub child_session_id: String,
        pub title: String,
        pub role: TaskRole,
        pub task: String,
        pub depth: u32,
        pub work_state: WorkState,
        #[serde(default)]
        pub summary: Option<String>,
        #[serde(default)]
        pub error: Option<String>,
        #[serde(default)]
        pub provider_id: Option<String>,
        #[serde(default)]
        pub model: Option<String>,
        #[serde(default)]
        pub runtime_id: Option<String>,
        #[serde(default)]
        pub isolation: WorkspaceIsolation,
        #[serde(default)]
        pub worktree_path: Option<String>,
        #[serde(default)]
        pub worktree_branch: Option<String>,
        #[serde(default)]
        pub delivered: bool,
        pub created_seq: u64,
        pub updated_seq: u64,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct DelegateTaskReq {
        pub parent_session_id: String,
        pub task: String,
        #[serde(default)]
        pub title: Option<String>,
        #[serde(default)]
        pub role: TaskRole,
        #[serde(default)]
        pub mode: TaskMode,
        #[serde(default)]
        pub isolation: WorkspaceIsolation,
        #[serde(default)]
        pub provider_id: Option<String>,
        #[serde(default)]
        pub model: Option<String>,
        #[serde(default)]
        pub runtime_id: Option<String>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct DelegateTaskRes {
        pub task: DelegatedTask,
        pub next: String,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct TaskStatusReq {
        pub task_id: String,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct TaskStatusRes {
        pub task: DelegatedTask,
        pub active_children: usize,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct TaskCancelReq {
        pub task_id: String,
        #[serde(default)]
        pub reason: Option<String>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct TaskCancelRes {
        pub task: DelegatedTask,
        pub cancelled_descendants: usize,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    pub struct ListTasksReq {
        #[serde(default)]
        pub parent_session_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    pub struct ListTasksRes {
        pub tasks: Vec<DelegatedTask>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct LaunchThreadReq {
        pub title: String,
        #[serde(default)]
        pub caller_session_id: Option<String>,
        #[serde(default)]
        pub message: Option<String>,
        #[serde(default)]
        pub provider_id: Option<String>,
        #[serde(default)]
        pub model: Option<String>,
        #[serde(default)]
        pub runtime_id: Option<String>,
        #[serde(default)]
        pub project_id: Option<String>,
        #[serde(default)]
        pub mode: TaskMode,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct LaunchThreadRes {
        pub session: SessionMeta,
        pub started: bool,
        #[serde(default)]
        pub summary: Option<String>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct ReadThreadReq {
        pub thread_id: String,
        #[serde(default)]
        pub after_seq: u64,
        #[serde(default)]
        pub limit: Option<usize>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct ReadThreadRes {
        pub session: Option<SessionMeta>,
        pub events: Vec<SessionEvent>,
        pub running: bool,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct SendThreadReq {
        pub thread_id: String,
        pub message: String,
        #[serde(default)]
        pub mode: ThreadSendMode,
        #[serde(default)]
        pub wait: bool,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct SendThreadRes {
        pub thread_id: String,
        pub dispatched: bool,
        #[serde(default)]
        pub summary: Option<String>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct WaitThreadReq {
        pub thread_id: String,
        #[serde(default)]
        pub until_delegated_work_settled: bool,
        #[serde(default)]
        pub timeout_ms: Option<u64>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct WaitThreadRes {
        pub thread_id: String,
        pub settled: bool,
        pub running: bool,
        pub active_children: usize,
        #[serde(default)]
        pub summary: Option<String>,
    }
}

pub mod swarm {
    use super::*;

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
        pub board_id: String,
        pub title: String,
        pub coordinator_session_id: String,
        pub members: Vec<SwarmMember>,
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
    pub struct SwarmReadRes {
        pub board: Option<SwarmBoard>,
        pub messages: Vec<SwarmMessage>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    pub struct SwarmStatusReq {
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
}

pub mod github {
    use super::*;

    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum GithubAuthMode {
        #[default]
        Token,
        AppInstallation,
        GhCli,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct GithubConfig {
        pub token: String,
        #[serde(default)]
        pub auth_mode: GithubAuthMode,
        #[serde(default)]
        pub account: Option<String>,
        #[serde(default)]
        pub app_id: Option<String>,
        #[serde(default)]
        pub installation_id: Option<String>,
        #[serde(default)]
        pub api_base: Option<String>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct GithubConfigureReq {
        pub token: String,
        #[serde(default)]
        pub auth_mode: GithubAuthMode,
        #[serde(default)]
        pub app_id: Option<String>,
        #[serde(default)]
        pub installation_id: Option<String>,
        #[serde(default)]
        pub api_base: Option<String>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct GithubStatusRes {
        pub connected: bool,
        #[serde(default)]
        pub account: Option<String>,
        #[serde(default)]
        pub auth_mode: Option<GithubAuthMode>,
        #[serde(default)]
        pub app_id: Option<String>,
        #[serde(default)]
        pub installation_id: Option<String>,
        pub api_base: String,
    }
}
