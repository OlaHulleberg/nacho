use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::tools::{PendingToolCall, ToolInvocation};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxTarget {
    #[serde(default)]
    pub provider_id: String,
    #[serde(default)]
    pub provider_service: String,
    #[serde(default)]
    pub instance_id: String,
    #[serde(default)]
    pub instance_generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceGitAccessReq {
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub root_session_id: String,
    #[serde(default)]
    pub handle: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logical_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invocation: Option<ToolInvocation>,
    #[serde(default)]
    pub target: SandboxTarget,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceGitAccessRes {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_url: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub helper_version: String,
    #[serde(default)]
    pub helper_source: String,
    #[serde(default)]
    pub expires_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<PendingToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push_result: Option<WorkspaceGitPushRes>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceGitInfoReq {
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub root_session_id: String,
    #[serde(default)]
    pub hydrate: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceGitInfoRes {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ref_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    #[serde(default)]
    pub dirty: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<u64>,
    #[serde(default)]
    pub binding_generation: u64,
    #[serde(default)]
    pub credential_generation: u64,
    #[serde(default)]
    pub policy_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<SandboxTarget>,
    #[serde(default)]
    pub workspace_session_id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceGitProofCommit {
    #[serde(default)]
    pub oid: String,
    #[serde(default)]
    pub raw_commit_base64: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceGitProofReq {
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub root_session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_oid: Option<String>,
    #[serde(default)]
    pub new_oid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default)]
    pub hydrate: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceGitProofRes {
    #[serde(default)]
    pub new_oid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_oid: Option<String>,
    #[serde(default)]
    pub commits: Vec<WorkspaceGitProofCommit>,
    #[serde(default)]
    pub shallow: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceGitAuthorizationBasis {
    #[default]
    ApprovedOnce,
    CurrentFullAccess,
    ThreadGrant,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceGitPermitReq {
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub root_session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invocation_id: Option<String>,
    #[serde(default)]
    pub handle: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_id: Option<String>,
    #[serde(default)]
    pub authorization: WorkspaceGitAuthorizationBasis,
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub repo: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<u64>,
    #[serde(default)]
    pub branch: String,
    #[serde(default)]
    pub ref_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_oid: Option<String>,
    #[serde(default)]
    pub new_oid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof_verdict: Option<String>,
    #[serde(default)]
    pub binding_generation: u64,
    #[serde(default)]
    pub credential_generation: u64,
    #[serde(default)]
    pub policy_revision: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceGitPushReq {
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub root_session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invocation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permit_id: Option<String>,
    #[serde(default)]
    pub target: SandboxTarget,
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub repo: String,
    #[serde(default)]
    pub branch: String,
    #[serde(default)]
    pub ref_name: String,
    #[serde(default)]
    pub source_sha: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_remote_sha: Option<String>,
    #[serde(default)]
    pub root: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logical_session_id: Option<String>,
    #[serde(default)]
    pub workspace_session_id: String,
    #[serde(default)]
    pub repo_id: Option<u64>,
    #[serde(default)]
    pub binding_generation: u64,
    #[serde(default)]
    pub credential_generation: u64,
    #[serde(default)]
    pub policy_revision: u64,
    #[serde(default)]
    pub authorization: WorkspaceGitAuthorizationBasis,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof_verdict: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceGitPushRes {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}
