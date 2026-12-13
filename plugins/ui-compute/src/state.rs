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
        #[serde(default)]
        starting: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attempt: Option<AcpAuthAttempt>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
}

const IN_FLIGHT_TTL_MS: u64 = 5 * 60 * 1_000;
const INSTALLING_BANNER: &str = "Installing agent runtime on host...";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ComputeUiState {
    #[serde(default)]
    pub sheet_revision: u64,
    #[serde(default)]
    pub host_check: Option<crate::connection::HostCheck>,
    #[serde(default)]
    pub saved_field: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_sheet: Option<ActiveSheet>,
    #[serde(default, rename = "notice", skip_serializing_if = "Option::is_none")]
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
    pub installing_started_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loading_integrations: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loading_started_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_acp_sync_ms: Option<u64>,
    #[serde(default)]
    pub custom_overage_cap: bool,
}

impl ComputeUiState {
    pub(crate) fn replace_sheet(&mut self, sheet: Option<ActiveSheet>) {
        self.sheet_revision = self.sheet_revision.wrapping_add(1);
        self.active_sheet = sheet;
        self.saved_field = None;
        self.banner = None;
    }

    pub(crate) fn set_installing(&mut self, harness_id: Option<String>) {
        self.installing_started_ms = harness_id.as_ref().map(|_| now_epoch_ms());
        self.installing_harness = harness_id;
    }

    pub(crate) fn set_loading_integrations(&mut self, harness_id: Option<String>) {
        self.loading_started_ms = harness_id.as_ref().map(|_| now_epoch_ms());
        self.loading_integrations = harness_id;
    }

    pub(crate) fn clear_in_flight(&mut self) -> bool {
        let mut changed = false;
        if self.installing_harness.take().is_some() {
            changed = true;
        }
        if self.installing_started_ms.take().is_some() {
            changed = true;
        }
        if self.loading_integrations.take().is_some() {
            changed = true;
        }
        if self.loading_started_ms.take().is_some() {
            changed = true;
        }
        if self.banner.as_deref() == Some(INSTALLING_BANNER) {
            self.banner = None;
            changed = true;
        }
        changed
    }

    pub(crate) fn expire_stale_in_flight(&mut self, now_ms: u64) -> bool {
        let mut changed = false;
        if self.installing_harness.is_some() && is_expired(self.installing_started_ms, now_ms) {
            self.installing_harness = None;
            self.installing_started_ms = None;
            if self.banner.as_deref() == Some(INSTALLING_BANNER) {
                self.banner = None;
            }
            changed = true;
        }
        if self.loading_integrations.is_some() && is_expired(self.loading_started_ms, now_ms) {
            self.loading_integrations = None;
            self.loading_started_ms = None;
            changed = true;
        }
        changed
    }
}

fn is_expired(started_ms: Option<u64>, now_ms: u64) -> bool {
    let Some(started) = started_ms else {
        return true;
    };
    if now_ms == 0 {
        return false;
    }
    started == 0 || now_ms.saturating_sub(started) >= IN_FLIGHT_TTL_MS
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn now_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) fn now_epoch_ms() -> u64 {
    0
}

pub(crate) async fn load<H: Host>(host: &H) -> ComputeUiState {
    let mut state: ComputeUiState = store::get(host, NAMESPACE, STATE_KEY)
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    if state.expire_stale_in_flight(now_epoch_ms()) {
        let _ = save(host, &state).await;
    }
    state
}

pub(crate) async fn clear_stale_on_mount<H: Host>(host: &H) {
    let Ok(Some(mut state)) = store::get::<ComputeUiState, _>(host, NAMESPACE, STATE_KEY).await
    else {
        return;
    };
    if state.clear_in_flight() || state.active_sheet.is_some() || state.banner.is_some() {
        state.replace_sheet(None);
        let _ = save(host, &state).await;
    }
}

pub(crate) async fn save<H: Host>(host: &H, state: &ComputeUiState) -> Result<(), HostError> {
    store::put(host, NAMESPACE, STATE_KEY, state).await
}
