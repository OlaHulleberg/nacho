use crate::llm::{ImageAttachment, ToolDef};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterToolReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_permission: Option<crate::permissions::PermissionReq>,
    pub plugin_id: String,
    pub service: String,
    pub def: ToolDef,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ListToolsRes {
    pub tools: Vec<ToolDef>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolInvocation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub external: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingToolCall {
    pub request_id: String,
    pub summary: String,
    #[serde(default)]
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InvokeToolReq {
    pub session_id: String,
    pub tool_name: String,
    pub arguments: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invocation: Option<ToolInvocation>,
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImageAttachment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<PendingToolCall>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvePendingToolReq {
    pub session_id: String,
    pub call_id: String,
    pub result: InvokeToolRes,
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

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ListToolsReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}
