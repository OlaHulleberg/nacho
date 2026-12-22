use nacho_contracts::llm::ModelConfig;
use nacho_contracts::orchestration::ThreadSendMode;
use nacho_contracts::session::SessionMeta;
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct ListThreadsReq {
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub include_subagents: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThreadEntry {
    pub session: SessionMeta,
    pub running: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListThreadsRes {
    pub threads: Vec<ThreadEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerLaunchReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<nacho_contracts::agent::AgentSource>,
    pub thread_id: String,
    pub title: String,
    #[serde(default)]
    pub caller_session_id: Option<String>,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub runtime_id: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub wait: bool,
    #[serde(default)]
    pub model_config: Option<ModelConfig>,
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub context_window: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerSendReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<nacho_contracts::agent::AgentSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation: Option<nacho_contracts::agent::AutomationSource>,
    pub thread_id: String,
    pub message: String,
    #[serde(default)]
    pub mode: ThreadSendMode,
    #[serde(default)]
    pub wait: bool,
    #[serde(default)]
    pub caller_session_id: Option<String>,
    #[serde(default)]
    pub fallback_model_config: Option<ModelConfig>,
    #[serde(default)]
    pub fallback_context_window: Option<u32>,
}
