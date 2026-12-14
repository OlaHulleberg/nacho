use crate::llm::ModelConfig;
use serde::{Deserialize, Serialize};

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
    pub images: Vec<crate::llm::ImageAttachment>,
    #[serde(default)]
    pub model_config: Option<ModelConfig>,
    #[serde(default)]
    pub max_steps: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParallelCall {
    pub service: String,
    pub method: String,
    pub input: serde_json::Value,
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginBatchReq {
    pub plugins: Vec<PluginArtifact>,
    pub receipt: Option<crate::storage::KvPutReq>,
    #[serde(default)]
    pub defer_if_busy: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginBatchRes {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub committed: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deferred: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct KernelWorkStatus {
    #[serde(default)]
    pub active_work_count: usize,
    #[serde(default)]
    pub is_idle: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginArtifact {
    pub plugin_id: String,
    pub version: String,
    pub min_contracts_version: String,
    pub sha256: String,
    pub wasm_base64: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CallProgressReq {
    pub value: Option<serde_json::Value>,
    pub on_drop: Option<String>,
    #[serde(default)]
    pub event: serde_json::Value,
}
