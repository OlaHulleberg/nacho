use nacho_contracts::storage::{KvGetReq, KvGetRes, KvPutReq};
use nacho_contracts::{services, topics};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void, encode};

pub(crate) const NAMESPACE: &str = "ui_state";
pub(crate) const KEY: &str = "studio";
pub(crate) const SIDEBAR_UI_KEY: &str = "sidebar_ui";
pub(crate) const CHANGES: &str = "changes";
pub(crate) const CHAT: &str = "chat";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct SidebarUiState {
    pub archived_open: bool,
    pub search_open: bool,
    pub rename: Option<String>,
    pub collapsed: std::collections::BTreeSet<String>,
    pub archiving_session_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct StudioState {
    pub selected_session_id: Option<String>,
    pub sidebar_open: bool,
    pub active_view: String,
    pub drawer: String,
    pub selected_file: Option<String>,
    pub search_query: String,
    pub selected_provider_id: String,
    pub settings_tab: String,
    pub theme_mode: String,
    #[serde(flatten)]
    pub preferences: serde_json::Map<String, serde_json::Value>,
    pub status_banner: Option<String>,
}

impl Default for StudioState {
    fn default() -> Self {
        Self {
            selected_session_id: None,
            sidebar_open: true,
            active_view: CHAT.to_owned(),
            drawer: CHANGES.to_owned(),
            selected_file: None,
            search_query: String::new(),
            selected_provider_id: String::new(),
            settings_tab: "agents".to_owned(),
            theme_mode: "dark".to_owned(),
            preferences: Default::default(),
            status_banner: None,
        }
    }
}

impl StudioState {
    pub(crate) fn is_dark(&self) -> bool {
        self.theme_mode != "light"
    }
}

pub(crate) async fn load<H: Host>(host: &H) -> Result<StudioState, HostError> {
    let request = KvGetReq {
        namespace: NAMESPACE.to_owned(),
        key: KEY.to_owned(),
    };
    let response: KvGetRes = call_json(host, services::STORAGE, "kv_get", &request).await?;
    match response.value {
        Some(value) => serde_json::from_value(value)
            .map_err(|error| HostError::new("decode", error.to_string())),
        None => Ok(StudioState::default()),
    }
}

pub(crate) async fn save<H: Host>(host: &H, state: &StudioState) -> Result<(), HostError> {
    let request = KvPutReq {
        namespace: NAMESPACE.to_owned(),
        key: KEY.to_owned(),
        value: encode(state)?,
    };
    call_void(host, services::STORAGE, "kv_put", &request).await
}

pub(crate) async fn load_sidebar_ui<H: Host>(host: &H) -> SidebarUiState {
    let request = KvGetReq {
        namespace: NAMESPACE.to_owned(),
        key: SIDEBAR_UI_KEY.to_owned(),
    };
    call_json::<_, _, KvGetRes>(host, services::STORAGE, "kv_get", &request)
        .await
        .ok()
        .and_then(|res| res.value)
        .and_then(|val| serde_json::from_value(val).ok())
        .unwrap_or_default()
}

pub(crate) async fn save_sidebar_ui<H: Host>(
    host: &H,
    state: &SidebarUiState,
) -> Result<(), HostError> {
    let request = KvPutReq {
        namespace: NAMESPACE.to_owned(),
        key: SIDEBAR_UI_KEY.to_owned(),
        value: encode(state)?,
    };
    call_void(host, services::STORAGE, "kv_put", &request).await
}

pub(crate) async fn emit_updated<H: Host>(host: &H) -> Result<(), HostError> {
    host.emit(topics::UI_UPDATED, json!({ "kind": "state" }))
        .await
}

pub(crate) fn payload_string(payload: &Value, key: &str) -> Option<String> {
    payload.get(key).and_then(Value::as_str).map(str::to_owned)
}