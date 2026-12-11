use nacho_contracts::acp_remote::AcpAuthAttempt;
use nacho_contracts::sandbox::SandboxConnectProbeRes;
use serde::{Deserialize, Serialize};

use crate::host::{Host, HostError};
use crate::manifest::{NAMESPACE, STATE_KEY};
use crate::store;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SheetFeedback {
    pub message: String,
    #[serde(default)]
    pub is_error: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum ActiveSheet {
    Provider {
        key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        connect_probe: Option<SandboxConnectProbeRes>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        feedback: Option<SheetFeedback>,
    },
    HarnessAuth {
        harness_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attempt: Option<AcpAuthAttempt>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    IntegrationConnect {
        harness_id: String,
        integration_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attempt: Option<AcpAuthAttempt>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ComputeUiState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_sheet: Option<ActiveSheet>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub banner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expanded_agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expanded_api_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_feedback: Option<SheetFeedback>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installing_harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loading_integrations: Option<String>,
    #[serde(default)]
    pub custom_overage_cap: bool,
}

pub(crate) async fn load<H: Host>(host: &H) -> ComputeUiState {
    store::get(host, NAMESPACE, STATE_KEY)
        .await
        .ok()
        .flatten()
        .unwrap_or_default()
}

pub(crate) async fn save<H: Host>(host: &H, state: &ComputeUiState) -> Result<(), HostError> {
    store::put(host, NAMESPACE, STATE_KEY, state).await
}
