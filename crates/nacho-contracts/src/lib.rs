use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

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
    pub const MARKETPLACE: &str = "service.marketplace";
}

pub mod topics {
    pub const SESSION_EVENT: &str = "session.event";
    pub const AGENT_STEP: &str = "agent.step";
    pub const AGENT_TOOL_CALL: &str = "agent.tool_call";
    pub const AGENT_TOOL_RESULT: &str = "agent.tool_result";
    pub const AGENT_DONE: &str = "agent.done";
    pub const UI_UPDATED: &str = "ui.updated";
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
}

pub mod session {
    use super::*;

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct SessionMeta {
        pub id: String,
        pub title: String,
        pub parent_session_id: Option<String>,
        pub forked_from_seq: Option<u64>,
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
    pub struct ChatMessage {
        pub role: String,
        #[serde(default)]
        pub content: String,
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
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct CompleteReq {
        pub config: ModelConfig,
        pub messages: Vec<ChatMessage>,
        #[serde(default)]
        pub tools: Vec<ToolDef>,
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
    pub struct CodeModeRunReq {
        pub session_id: String,
        pub code: String,
        #[serde(default = "default_language")]
        pub language: String,
        #[serde(default)]
        pub backend: ExecBackendHint,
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
}

pub mod marketplace {
    use super::*;

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct PluginPackage {
        pub id: String,
        pub version: String,
        pub description: String,
        pub sha256: String,
        pub download_url: String,
        #[serde(default)]
        pub provides: Vec<String>,
        #[serde(default)]
        pub requires: Vec<String>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct RegistryIndex {
        pub packages: Vec<PluginPackage>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct InstalledRecord {
        pub id: String,
        pub version: String,
        pub sha256: String,
        pub source_url: String,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct SearchReq {
        #[serde(default)]
        pub query: String,
        #[serde(default)]
        pub registry_url: Option<String>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct SearchRes {
        pub packages: Vec<PluginPackage>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct InstallReq {
        pub id: String,
        #[serde(default)]
        pub registry_url: Option<String>,
        #[serde(default)]
        pub package: Option<PluginPackage>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct RemoveReq {
        pub id: String,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct PublishReq {
        pub registry_url: String,
        pub package: PluginPackage,
        #[serde(default)]
        pub token: Option<String>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct SelfUpdateReq {
        pub package: PluginPackage,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct InstalledListRes {
        pub installed: Vec<InstalledRecord>,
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

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    pub enum UiSlot {
        Sidebar,
        TopBar,
        StatusBar,
        InspectorTab { title: String },
        TimelineCard { event_kind: String },
        ComposerAction,
        MainView,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    #[serde(tag = "type", rename_all = "snake_case")]
    pub enum UiNode {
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
        Code {
            value: String,
            #[serde(default)]
            language: Option<String>,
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

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct UnregisterPluginUiReq {
        pub plugin_id: String,
    }

    #[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
    pub struct UiSnapshot {
        #[serde(default)]
        pub surfaces: Vec<UiSurface>,
        #[serde(default)]
        pub theme: ThemePatch,
        #[serde(default)]
        pub layout: LayoutPatch,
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
