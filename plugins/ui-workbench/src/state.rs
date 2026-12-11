use nacho_contracts::storage::{KvGetReq, KvGetRes, KvPutReq};
use nacho_contracts::{services, topics};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void, encode};

pub(crate) const NAMESPACE: &str = "ui_state";
pub(crate) const KEY: &str = "studio";
pub(crate) const CHANGES_EXPANDED_KEY: &str = "workbench_changes_expanded";
pub(crate) const PREV_AGENTS_EXPANDED_KEY: &str = "workbench_prev_agents_expanded";
pub(crate) const PREV_AGENTS_ALL_KEY: &str = "workbench_prev_agents_all";
pub(crate) const CHANGES: &str = "changes";
pub(crate) const CHAT: &str = "chat";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct StudioState {
    pub selected_session_id: Option<String>,
    pub sidebar_open: bool,
    pub active_view: String,
    pub drawer: String,
    pub changes_expanded: bool,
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
            changes_expanded: false,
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
    pub(crate) fn drawer_is(&self, name: &str) -> bool {
        self.drawer == name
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

pub(crate) async fn load_changes_expanded<H: Host>(host: &H) -> bool {
    load_flag(host, CHANGES_EXPANDED_KEY).await
}

pub(crate) async fn save_changes_expanded<H: Host>(
    host: &H,
    expanded: bool,
) -> Result<(), HostError> {
    save_flag(host, CHANGES_EXPANDED_KEY, expanded).await
}

pub(crate) async fn load_prev_agents_expanded<H: Host>(host: &H) -> bool {
    load_flag(host, PREV_AGENTS_EXPANDED_KEY).await
}

pub(crate) async fn save_prev_agents_expanded<H: Host>(
    host: &H,
    expanded: bool,
) -> Result<(), HostError> {
    save_flag(host, PREV_AGENTS_EXPANDED_KEY, expanded).await
}

pub(crate) async fn load_prev_agents_all<H: Host>(host: &H) -> bool {
    load_flag(host, PREV_AGENTS_ALL_KEY).await
}

pub(crate) async fn save_prev_agents_all<H: Host>(
    host: &H,
    show_all: bool,
) -> Result<(), HostError> {
    save_flag(host, PREV_AGENTS_ALL_KEY, show_all).await
}

async fn load_flag<H: Host>(host: &H, key: &str) -> bool {
    let request = KvGetReq {
        namespace: NAMESPACE.to_owned(),
        key: key.to_owned(),
    };
    call_json::<_, _, KvGetRes>(host, services::STORAGE, "kv_get", &request)
        .await
        .ok()
        .and_then(|res| res.value)
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
}

async fn save_flag<H: Host>(host: &H, key: &str, value: bool) -> Result<(), HostError> {
    let request = KvPutReq {
        namespace: NAMESPACE.to_owned(),
        key: key.to_owned(),
        value: json!(value),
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