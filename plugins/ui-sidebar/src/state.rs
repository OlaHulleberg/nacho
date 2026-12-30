use std::cmp::Reverse;
use std::collections::HashMap;

use nacho_contracts::session::SessionMeta;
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
    #[serde(default)]
    pub zone_filter: Option<String>,
    pub pinned_threads: Vec<String>,
    pub thread_order: Vec<String>,
    pub archived_open: bool,
    pub search_open: bool,
    pub rename: Option<String>,
    pub undo: Option<ArchiveUndo>,
    pub archive_revision: u64,
    pub search_cursor: usize,
    pub search_epoch: u64,
    pub sign_out_confirm: Option<PendingSignOut>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PendingSignOut {
    pub provider_id: String,
    pub label: String,
    #[serde(default)]
    pub identity: Option<String>,
    pub service: String,
    pub plugin_id: String,
    pub action_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ArchiveUndo {
    pub session_id: String,
    pub reopen: bool,
    #[serde(default)]
    pub pin_index: Option<usize>,
    #[serde(default)]
    pub expires_at_ms: u64,
}

pub(crate) const UNDO_MOTION_MS: u32 = 160;

impl SidebarUiState {
    pub(crate) fn sort_threads(&self, threads: &mut [&SessionMeta]) {
        let positions: HashMap<_, _> = self
            .thread_order
            .iter()
            .enumerate()
            .map(|(i, id)| (id.as_str(), i))
            .collect();
        threads.sort_by_cached_key(|s| {
            (
                positions.get(s.id.as_str()).copied(),
                Reverse((s.created_at_ms, s.id.as_str())),
            )
        });
    }

    pub(crate) fn unpin(&mut self, id: &str) -> Option<usize> {
        let index = self.pinned_threads.iter().position(|pin| pin == id)?;
        self.pinned_threads.retain(|pin| pin != id);
        Some(index)
    }

    pub(crate) fn title_field(&self, id: &str) -> String {
        if self.search_epoch == 0 {
            format!("title-{id}")
        } else {
            format!("title-{id}-{}", self.search_epoch)
        }
    }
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
            settings_tab: "general".to_owned(),
            theme_mode: "dark".to_owned(),
            preferences: Default::default(),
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

pub(crate) async fn load_sidebar_ui<H: Host>(host: &H) -> SidebarUiState {
    let request = KvGetReq {
        namespace: NAMESPACE.to_owned(),
        key: SIDEBAR_UI_KEY.to_owned(),
    };
    let mut ui: SidebarUiState =
        call_json::<_, _, KvGetRes>(host, services::STORAGE, "kv_get", &request)
            .await
            .ok()
            .and_then(|res| res.value)
            .and_then(|val| serde_json::from_value(val).ok())
            .unwrap_or_default();
    ui.undo = ui.undo.filter(|undo| undo.expires_at_ms > host.now_ms());
    ui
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

pub(crate) fn rail_update() -> Value {
    json!({ "kind": "state", "slot": "left_rail" })
}

pub(crate) async fn emit_rail_updated<H: Host>(host: &H) -> Result<(), HostError> {
    host.emit(topics::UI_UPDATED, rail_update()).await
}

pub(crate) fn payload_string(payload: &Value, key: &str) -> Option<String> {
    payload.get(key).and_then(Value::as_str).map(str::to_owned)
}
