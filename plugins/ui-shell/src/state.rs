use nacho_contracts::storage::{KvGetReq, KvGetRes, KvPutReq};
use nacho_contracts::{services, topics};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void, encode};

pub(crate) const MIN_RAIL_WIDTH: u16 = 200;
pub(crate) const MAX_RAIL_WIDTH: u16 = 480;
pub(crate) const NAMESPACE: &str = "ui_state";
pub(crate) const KEY: &str = "studio";
pub(crate) const PREVIOUS_VIEW_KEY: &str = "previous_view";
pub(crate) const CLOSED: &str = "closed";
pub(crate) const CHANGES: &str = "changes";
pub(crate) const CHAT: &str = "chat";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct StudioState {
    pub selected_session_id: Option<String>,
    pub sidebar_open: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sidebar_width: Option<u16>,
    pub active_view: String,
    pub drawer: String,
    pub selected_file: Option<String>,
    pub search_query: String,
    pub selected_provider_id: String,
    pub settings_tab: String,
    pub theme_mode: String,
    #[serde(flatten)]
    pub preferences: serde_json::Map<String, serde_json::Value>,
    pub use_system_titlebar: bool,
    pub status_banner: Option<String>,
}

impl StudioState {
    pub(crate) fn navigate(&mut self, view: &str) {
        if self.active_view != view {
            self.active_view = view.to_owned();
            self.preferences.remove("focus");
            self.clear_view_state();
        }
    }

    pub(crate) fn clear_view_state(&mut self) {
        self.selected_file = None;
        self.status_banner = None;
    }

    pub(crate) fn focused(&self) -> bool {
        self.active_view == CHAT
            && self
                .preferences
                .get("focus")
                .and_then(Value::as_bool)
                .unwrap_or(false)
    }
}

impl Default for StudioState {
    fn default() -> Self {
        Self {
            selected_session_id: None,
            sidebar_open: true,
            sidebar_width: None,
            active_view: CHAT.to_owned(),
            drawer: CHANGES.to_owned(),
            selected_file: None,
            search_query: String::new(),
            selected_provider_id: String::new(),
            settings_tab: "agents".to_owned(),
            theme_mode: "dark".to_owned(),
            preferences: Default::default(),
            use_system_titlebar: false,
            status_banner: None,
        }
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

pub(crate) async fn load_previous_view<H: Host>(host: &H) -> Result<Option<String>, HostError> {
    let request = KvGetReq {
        namespace: NAMESPACE.to_owned(),
        key: PREVIOUS_VIEW_KEY.to_owned(),
    };
    let response: KvGetRes = call_json(host, services::STORAGE, "kv_get", &request).await?;
    match response.value {
        Some(value) => serde_json::from_value(value)
            .map_err(|error| HostError::new("decode", error.to_string())),
        None => Ok(None),
    }
}

pub(crate) async fn save_previous_view<H: Host>(
    host: &H,
    view: Option<&str>,
) -> Result<(), HostError> {
    let request = KvPutReq {
        namespace: NAMESPACE.to_owned(),
        key: PREVIOUS_VIEW_KEY.to_owned(),
        value: encode(&view)?,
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

pub(crate) async fn forget_views<H: Host>(
    host: &H,
    removed: &[String],
) -> Result<StudioState, HostError> {
    let mut studio = load(host).await?;
    if removed.contains(&studio.active_view) {
        studio.navigate(CHAT);
        save(host, &studio).await?;
        save_previous_view(host, None).await?;
    } else if load_previous_view(host)
        .await?
        .is_some_and(|view| removed.contains(&view))
    {
        save_previous_view(host, None).await?;
    }
    Ok(studio)
}
