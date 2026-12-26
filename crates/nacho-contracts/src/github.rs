use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const NACHO_APP_ID: &str = "6285716";
pub const NACHO_BOT_LOGIN: &str = "nacho-app[bot]";
pub const NACHO_COAUTHOR_NAME: &str = "Nacho";
pub const NACHO_COAUTHOR_EMAIL: &str = "370770757+nacho-app[bot]@users.noreply.github.com";
pub const NACHO_COAUTHOR_TRAILER: &str =
    "Co-authored-by: Nacho <370770757+nacho-app[bot]@users.noreply.github.com>";

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GithubAuthMode {
    #[default]
    Token,
    AppInstallation,
    AppUser,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_generation: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_revision: Option<u64>,
    #[serde(default = "default_true")]
    pub coauthor_commits: bool,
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GithubCloudWritePolicy {
    ReadOnly,
    Ask,
    #[default]
    FullAccess,
}

impl GithubCloudWritePolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::Ask => "ask",
            Self::FullAccess => "full_access",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "read_only" | "read-only" | "readonly" => Some(Self::ReadOnly),
            "ask" | "ask_before_writing" | "ask-before-writing" | "supervised" => Some(Self::Ask),
            "full_access" | "full-access" | "allow_all" | "allow-all" | "auto" => {
                Some(Self::FullAccess)
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubCloudRepoPolicy {
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub repo: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<GithubCloudWritePolicy>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub protected_branches: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_branch_prefixes: Vec<String>,
    #[serde(default)]
    pub allow_tags: bool,
    #[serde(default)]
    pub allow_delete: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubCloudEffectivePolicy {
    #[serde(default)]
    pub access: GithubCloudWritePolicy,
    #[serde(default)]
    pub protected_branches: Vec<String>,
    #[serde(default)]
    pub allowed_branch_prefixes: Vec<String>,
    #[serde(default)]
    pub allow_tags: bool,
    #[serde(default)]
    pub allow_delete: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubCloudDeviceFlowView {
    pub user_code: String,
    pub verification_uri: String,
    pub expires_at_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubGitIdentity {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub email: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubCloudAccountView {
    #[serde(default)]
    pub connected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_mode: Option<GithubAuthMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installation_id: Option<String>,
    #[serde(default)]
    pub credential_generation: u64,
    #[serde(default)]
    pub policy: GithubCloudWritePolicy,
    #[serde(default)]
    pub policy_revision: u64,
    #[serde(default)]
    pub git_identity: GithubGitIdentity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_name_override: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_email_override: Option<String>,
    #[serde(default)]
    pub git_identity_revision: u64,
    #[serde(default = "default_true")]
    pub coauthor_commits: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    #[serde(default)]
    pub capability_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repo_policies: Vec<GithubCloudRepoPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_flow: Option<GithubCloudDeviceFlowView>,
}

impl Default for GithubCloudAccountView {
    fn default() -> Self {
        Self {
            connected: false,
            auth_mode: None,
            account: None,
            app_id: None,
            installation_id: None,
            credential_generation: 0,
            policy: GithubCloudWritePolicy::default(),
            policy_revision: 0,
            git_identity: GithubGitIdentity::default(),
            git_name_override: None,
            git_email_override: None,
            git_identity_revision: 0,
            coauthor_commits: true,
            warning: None,
            capability_version: 0,
            updated_at_ms: None,
            repo_policies: Vec::new(),
            device_flow: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubAuthoritySetPolicyReq {
    pub policy: GithubCloudWritePolicy,
    #[serde(default)]
    pub expected_policy_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_generation: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_policies: Option<Vec<GithubCloudRepoPolicy>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubAuthoritySetRepoPolicyReq {
    pub repo_policy: GithubCloudRepoPolicy,
    pub expected_policy_revision: u64,
    #[serde(default)]
    pub expected_generation: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubAuthoritySetCoauthorReq {
    pub coauthor_commits: bool,
    #[serde(default)]
    pub expected_generation: Option<u64>,
    #[serde(default)]
    pub expected_policy_revision: u64,
    #[serde(default)]
    pub expected_git_identity_revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubAuthoritySetGitIdentityReq {
    #[serde(default)]
    pub git_name: Option<String>,
    #[serde(default)]
    pub git_email: Option<String>,
    #[serde(default)]
    pub expected_generation: Option<u64>,
    pub expected_policy_revision: u64,
    pub expected_git_identity_revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubRuntimeAuthRes {
    #[serde(default)]
    pub connected: bool,
    #[serde(default)]
    pub git_name: String,
    #[serde(default)]
    pub git_email: String,
    #[serde(default)]
    pub credential_generation: u64,
    #[serde(default)]
    pub policy_revision: u64,
    #[serde(default)]
    pub git_identity_revision: u64,
    #[serde(default = "default_true")]
    pub coauthor_commits: bool,
}

impl Default for GithubRuntimeAuthRes {
    fn default() -> Self {
        Self {
            connected: false,
            git_name: String::new(),
            git_email: String::new(),
            credential_generation: 0,
            policy_revision: 0,
            git_identity_revision: 0,
            coauthor_commits: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubAuthorityDeleteRepoPolicyReq {
    pub owner: String,
    pub repo: String,
    pub expected_policy_revision: u64,
    #[serde(default)]
    pub expected_generation: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GithubAuthorityApiReq {
    pub method: String,
    pub relative_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_generation: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_policy_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accept: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubAuthorityApiRes {
    #[serde(default)]
    pub status: u16,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_base64: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudGitPermitReport {
    #[serde(default)]
    pub permit_id: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub authorization: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_request_id: Option<String>,
    #[serde(default)]
    pub binding_generation: u64,
    #[serde(default)]
    pub credential_generation: u64,
    #[serde(default)]
    pub policy_revision: u64,
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub repo: String,
    #[serde(default)]
    pub ref_name: String,
    #[serde(default)]
    pub old_oid: String,
    #[serde(default)]
    pub new_oid: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudGitPermitUpdate {
    #[serde(default)]
    pub permit_id: String,
    #[serde(default)]
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudGitFinishReq {
    #[serde(default)]
    pub invocation_id: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub logical_session_id: String,
    #[serde(default)]
    pub root_session_id: String,
    #[serde(default)]
    pub workspace_session_id: String,
    #[serde(default)]
    pub permits: Vec<CloudGitPermitReport>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudGitFinishRes {
    #[serde(default)]
    pub permits: Vec<CloudGitPermitUpdate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<crate::tools::PendingToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudPushIntentReq {
    #[serde(default)]
    pub invocation_id: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub logical_session_id: String,
    #[serde(default)]
    pub root_session_id: String,
    #[serde(default)]
    pub workspace_session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    #[serde(default)]
    pub external: bool,
    #[serde(default)]
    pub binding_generation: u64,
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub repo: String,
    #[serde(default)]
    pub repo_id: Option<u64>,
    #[serde(default)]
    pub branch: String,
    #[serde(default)]
    pub ref_name: String,
    #[serde(default)]
    pub old_oid: String,
    #[serde(default)]
    pub new_oid: String,
    #[serde(default)]
    pub commits: Vec<crate::workspace_git::WorkspaceGitProofCommit>,
    #[serde(default)]
    pub shallow: bool,
    #[serde(default)]
    pub credential_generation: u64,
    #[serde(default)]
    pub policy_revision: u64,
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
pub struct CloudPushIntentRes {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permit_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<crate::tools::PendingToolCall>,
}
