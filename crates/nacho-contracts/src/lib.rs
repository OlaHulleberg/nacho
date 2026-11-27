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
}

pub mod topics {
    pub const SESSION_EVENT: &str = "session.event";
    pub const AGENT_STEP: &str = "agent.step";
    pub const AGENT_TOOL_CALL: &str = "agent.tool_call";
    pub const AGENT_TOOL_RESULT: &str = "agent.tool_result";
    pub const AGENT_DONE: &str = "agent.done";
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
