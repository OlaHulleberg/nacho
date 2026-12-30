use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::llm::{ImageAttachment, PermissionMode, ReasoningEffort, ReasoningOption};
use crate::providers::FastModelCandidate;
use crate::usage::UsageLimitWindow;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcpHostReadiness {
    #[default]
    Ready,
    NeedsSetup,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcpHostKind {
    #[default]
    StaticHttp,
    OnDemand,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcpProtocol {
    #[default]
    AcpStdio,
    CliJsonStream,
    JsonRpcThreadStream,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcpJsonlDialect {
    #[default]
    PlainText,
    AssistantContentStream,
    ThreadItemStream,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum AcpMcpDelivery {
    #[default]
    AcpSessionServers,
    JsonFileFlag {
        flag: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        strict_args: Vec<String>,
    },
    TemplatedArgsAndEnv {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env: BTreeMap<String, String>,
    },
    EnvOnly,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum AcpImageDelivery {
    #[default]
    None,
    AcpPromptBlocks,
    TempFileFlag {
        flag: String,
    },
    StdinUserMessageJson {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        extra_args: Vec<String>,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AcpModelDiscovery {
    #[default]
    AcpSession,
    ControlInitialize {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
    },
    JsonRpcModelList {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AcpUsageLimitsProbe {
    #[default]
    None,
    JsonRpcRateLimitsRead {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
    },
    ControlGetUsage {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
    },
    IntegrationApiGet {
        path: String,
    },
    AcpExtMethod {
        method: String,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpPermissionBinding {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_mode_id: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpAgentOnlySpec {
    pub default_permission_mode: PermissionMode,
    #[serde(default)]
    pub resend_current_model: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpCodeLoginSpec {
    pub authorization_endpoint: String,
    pub redirect_uri: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcpSteering {
    #[default]
    Advertised,
    SupersedingPrompt,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpHarnessLaunchSpec {
    #[serde(default)]
    pub acp_steering: AcpSteering,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_only: Option<AcpAgentOnlySpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_login: Option<AcpCodeLoginSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub base_args: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ephemeral_args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub ephemeral_env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub ephemeral_thread_params: serde_json::Map<String, Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resume_prefix_args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_flag: Option<String>,
    #[serde(default)]
    pub resume_positional_id: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub first_turn_args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_flag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt_flag: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disable_tools_args: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disable_tools_first_turn_args: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disable_tools_with_mcp_args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub disable_tools_env: BTreeMap<String, String>,
    #[serde(default)]
    pub mcp_delivery: AcpMcpDelivery,
    #[serde(default)]
    pub image_delivery: AcpImageDelivery,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub delete_session_args: Vec<String>,
    #[serde(default)]
    pub jsonl_dialect: AcpJsonlDialect,
    #[serde(default)]
    pub model_discovery: AcpModelDiscovery,
    #[serde(default)]
    pub usage_limits_probe: AcpUsageLimitsProbe,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort_flag: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effort_args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub permission_modes: BTreeMap<PermissionMode, AcpPermissionBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode_config_id: Option<String>,
    #[serde(default)]
    pub persistent_stdin_turns: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub persistent_stdin_args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_server_command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_path_dirs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpConfigField {
    pub key: String,
    pub label: String,
    pub placeholder: String,
    pub action: String,
    #[serde(default)]
    pub secret: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_value: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpActionButton {
    pub id: String,
    pub label: String,
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpHostDescriptor {
    pub id: String,
    pub plugin_id: String,
    pub service: String,
    pub label: String,
    pub icon: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<String>,
    #[serde(default)]
    pub kind: AcpHostKind,
    #[serde(default)]
    pub priority: i32,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub readiness: AcpHostReadiness,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_detail: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub config_fields: Vec<AcpConfigField>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<AcpActionButton>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterAcpHostReq {
    pub host: AcpHostDescriptor,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnregisterAcpHostReq {
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetAcpHostEnabledReq {
    pub host_id: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterAcpHarnessReq {
    pub harness: AcpHarnessProfile,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnregisterAcpHarnessReq {
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnsureAcpEndpointReq {
    #[serde(default = "crate::session::default_zone_id")]
    pub zone_id: String,
    pub session_id: String,
    #[serde(default = "default_idle_timeout")]
    pub idle_timeout_secs: u64,
    #[serde(default)]
    pub force_refresh: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpHostEndpoint {
    pub host_id: String,
    pub endpoint_url: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub ephemeral: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpSessionReq {
    pub session_id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpHostStatusRes {
    pub host_id: String,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub detected_harnesses: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcpAuthChallengeKind {
    #[default]
    EnterCodeOnSite,
    PasteCodeBack,
    AwaitApproval,
    Secret,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcpAuthState {
    #[default]
    Unknown,
    SignedOut,
    Pending,
    SignedIn,
    Error,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpIntegrationApiSpec {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub serve_args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password_env: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub basic_user: Option<String>,
    pub list_path: String,
    pub connect_key_path: String,
    pub connect_oauth_path: String,
    pub poll_oauth_path: String,
    pub complete_oauth_path: String,
    pub delete_credential_path: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpHarnessAuthSpec {
    #[serde(default)]
    pub challenge_kind: AcpAuthChallengeKind,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub login_args: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub status_args: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub logout_args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_auth_method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integration_api: Option<AcpIntegrationApiSpec>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcpIntegrationMethodKind {
    #[default]
    Key,
    OAuth,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpIntegrationFormChoice {
    pub value: String,
    pub label: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpIntegrationFormField {
    pub key: String,
    #[serde(default)]
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_value: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<AcpIntegrationFormChoice>,
    #[serde(default)]
    pub hidden: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpIntegrationMethod {
    pub id: String,
    #[serde(default)]
    pub kind: AcpIntegrationMethodKind,
    pub label: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub form: Vec<AcpIntegrationFormField>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpIntegrationConnection {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(default)]
    pub removable: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpIntegrationInfo {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub methods: Vec<AcpIntegrationMethod>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub connections: Vec<AcpIntegrationConnection>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpHarnessIntegrations {
    pub harness_id: String,
    #[serde(default)]
    pub host_id: String,
    #[serde(default)]
    pub installed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub integrations: Vec<AcpIntegrationInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at_ms: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpAuthStatus {
    pub harness_id: String,
    #[serde(default)]
    pub host_id: String,
    #[serde(default)]
    pub state: AcpAuthState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpProxyAuthStartReq {
    pub harness: AcpHarnessProfile,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpAuthAttempt {
    pub attempt_id: String,
    pub harness_id: String,
    #[serde(default)]
    pub host_id: String,
    #[serde(default)]
    pub challenge_kind: AcpAuthChallengeKind,
    #[serde(default)]
    pub state: AcpAuthState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpProxyAuthStatusReq {
    pub harness: AcpHarnessProfile,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpProxyAuthRespondReq {
    pub response: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpProxyAuthKeyReq {
    pub harness: AcpHarnessProfile,
    pub secret: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpHarnessAuthReq {
    pub harness_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpAuthPollReq {
    pub attempt_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpAuthSubmitReq {
    pub attempt_id: String,
    pub response: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpAuthSetKeyReq {
    pub harness_id: String,
    pub secret: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpConnectIntegrationKeyReq {
    pub harness_id: String,
    pub integration_id: String,
    pub key: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub answers: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpStartIntegrationOAuthReq {
    pub harness_id: String,
    pub integration_id: String,
    pub method_id: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub answers: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpDisconnectIntegrationReq {
    pub harness_id: String,
    pub credential_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpProxyInstallReq {
    pub harness: AcpHarnessProfile,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpProxyIntegrationsListReq {
    pub harness: AcpHarnessProfile,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpProxyIntegrationKeyReq {
    pub harness: AcpHarnessProfile,
    pub integration_id: String,
    pub key: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub answers: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpProxyIntegrationOAuthReq {
    pub harness: AcpHarnessProfile,
    pub integration_id: String,
    pub method_id: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub answers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpProxyIntegrationDisconnectReq {
    pub harness: AcpHarnessProfile,
    pub credential_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AcpLatestVersionSource {
    JsonHttp { url: String, pointer: String },
    PlainTextHttp { url: String },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpHarnessUpdateSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_major_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub version_args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_source: Option<AcpLatestVersionSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_command: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcpUpdatePhase {
    #[default]
    Idle,
    Updating,
    Succeeded,
    Unchanged,
    Failed,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpHarnessVersionStatus {
    pub harness_id: String,
    #[serde(default)]
    pub host_id: String,
    #[serde(default)]
    pub installed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_version: Option<String>,
    #[serde(default)]
    pub update_available: bool,
    #[serde(default)]
    pub phase: AcpUpdatePhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpProxyVersionsCheckReq {
    pub harnesses: Vec<AcpHarnessProfile>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpProxyInstalledVersion {
    pub harness_id: String,
    #[serde(default)]
    pub installed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpProxyVersionsCheckRes {
    #[serde(default)]
    pub versions: Vec<AcpProxyInstalledVersion>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpProxyUpdateReq {
    pub harness: AcpHarnessProfile,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpProxyUpdateRes {
    pub harness_id: String,
    #[serde(default)]
    pub installed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpCheckVersionsReq {
    #[serde(default)]
    pub force: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpDismissUpdateReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpHarnessProfile {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_id: Option<String>,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub protocol: AcpProtocol,
    #[serde(default)]
    pub priority: i32,
    #[serde(default = "default_true")]
    pub disable_default_tools: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub launch: AcpHarnessLaunchSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<AcpHarnessAuthSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<AcpHarnessUpdateSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fast_models: Vec<FastModelCandidate>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub model_labels: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_flag: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub model_reasoning_levels: BTreeMap<String, Vec<ReasoningEffort>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpStaticEndpointConfig {
    #[serde(default)]
    pub endpoint_url: String,
    #[serde(default)]
    pub bearer_token: String,
    #[serde(default)]
    pub extra_headers: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpRemoteConfig {
    #[serde(default = "default_host_id")]
    pub active_host_id: String,
    #[serde(default = "default_idle_timeout")]
    pub idle_timeout_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_public_base_url: Option<String>,
    #[serde(default)]
    pub static_http: AcpStaticEndpointConfig,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled_hosts: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled_harnesses: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub custom_harnesses: Vec<AcpHarnessProfile>,
}

impl Default for AcpRemoteConfig {
    fn default() -> Self {
        Self {
            active_host_id: default_host_id(),
            idle_timeout_secs: default_idle_timeout(),
            mcp_public_base_url: None,
            static_http: AcpStaticEndpointConfig::default(),
            disabled_hosts: Vec::new(),
            disabled_harnesses: Vec::new(),
            custom_harnesses: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListAcpRemoteRes {
    pub active_host_id: String,
    pub idle_timeout_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_public_base_url: Option<String>,
    #[serde(default)]
    pub hosts: Vec<AcpHostDescriptor>,
    #[serde(default)]
    pub harnesses: Vec<AcpHarnessProfile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub auth_statuses: Vec<AcpAuthStatus>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub harness_integrations: Vec<AcpHarnessIntegrations>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub version_statuses: Vec<AcpHarnessVersionStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpMcpBinding {
    pub url: String,
    pub token: String,
    #[serde(default = "default_mcp_name")]
    pub server_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpDiscoveredModel {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub service_tiers: Vec<crate::providers::ServiceTier>,
    #[serde(default)]
    pub supports_audio: bool,
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasoning_levels: Vec<ReasoningEffort>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasoning_options: Vec<ReasoningOption>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpDiscoveredCatalog {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<AcpDiscoveredModel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_config_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thought_config_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode_config_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub available_modes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcpProxyModelsReq {
    pub harness: AcpHarnessProfile,
    #[serde(default)]
    pub force: bool,
}

pub type AcpProxyModelsRes = AcpDiscoveredCatalog;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AcpProxyModelsBatchReq {
    pub harnesses: Vec<AcpProxyModelsReq>,
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpProxyModelsBatchItem {
    pub harness_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<AcpProxyModelsRes>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpProxyModelsBatchRes {
    #[serde(default)]
    pub items: Vec<AcpProxyModelsBatchItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcpProxyUsageLimitsReq {
    pub harness: AcpHarnessProfile,
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AcpProxyUsageLimitsRes {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub banked_resets: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<UsageLimitWindow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AcpProxyUsageLimitsBatchReq {
    pub harnesses: Vec<AcpProxyUsageLimitsReq>,
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AcpProxyUsageLimitsBatchItem {
    pub harness_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<AcpProxyUsageLimitsRes>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AcpProxyUsageLimitsBatchRes {
    #[serde(default)]
    pub items: Vec<AcpProxyUsageLimitsBatchItem>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcpQuestionMode {
    #[default]
    Text,
    Interactive,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcpProxyTurnReq {
    #[serde(default)]
    pub question_mode: AcpQuestionMode,
    pub session_id: String,
    pub turn_id: u64,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImageAttachment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audio: Vec<crate::llm::AudioAttachment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    #[serde(default)]
    pub fresh: bool,
    #[serde(default)]
    pub ephemeral: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_session_id: Option<String>,
    pub harness: AcpHarnessProfile,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp: Option<AcpMcpBinding>,
    #[serde(default = "default_idle_timeout")]
    pub idle_timeout_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort_value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_config_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thought_config_id: Option<String>,
    #[serde(default)]
    pub permission_mode: PermissionMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode_config_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub available_modes: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AcpProxyDeleteReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<AcpHarnessProfile>,
}

fn default_host_id() -> String {
    "http".to_owned()
}

fn default_idle_timeout() -> u64 {
    60
}

fn default_true() -> bool {
    true
}

fn default_mcp_name() -> String {
    "nacho".to_owned()
}
