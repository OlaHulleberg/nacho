use std::collections::BTreeSet;

use nacho_contracts::services;
use nacho_contracts::session::ListSessionsRes;
use nacho_contracts::storage::{KvGetReq, KvGetRes, KvPutReq};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::api::BUILTIN_VIEWS;
use crate::extensions;
use crate::host::{Host, HostError, call_json, call_void, encode};
use crate::state::{NAMESPACE, StudioState, load as load_studio};

pub(crate) const NAV_HISTORY_KEY: &str = "nav_history";
const MAX_HISTORY: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct NavEntry {
    pub active_view: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_tab: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_file: Option<String>,
}

impl NavEntry {
    pub(crate) fn from_studio(studio: &StudioState) -> Self {
        Self {
            active_view: studio.active_view.clone(),
            selected_session_id: studio.selected_session_id.clone(),
            settings_tab: (studio.active_view == "settings").then(|| studio.settings_tab.clone()),
            selected_file: studio.selected_file.clone(),
        }
    }

    pub(crate) fn apply_to(&self, studio: &mut StudioState) {
        studio.active_view = self.active_view.clone();
        studio.selected_session_id = self.selected_session_id.clone();
        if let Some(tab) = &self.settings_tab {
            studio.settings_tab = tab.clone();
        }
        studio.selected_file = self.selected_file.clone();
        studio.status_banner = None;
        studio.preferences.remove("focus");
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct NavHistory {
    #[serde(default)]
    pub entries: Vec<NavEntry>,
    #[serde(default)]
    pub index: usize,
}

impl NavHistory {
    pub(crate) fn record(&mut self, entry: NavEntry) -> bool {
        if !self.entries.is_empty() {
            self.index = self.index.min(self.entries.len() - 1);
            if self.entries.get(self.index) == Some(&entry) {
                return false;
            }
            self.entries.truncate(self.index + 1);
        }
        self.entries.push(entry);
        if self.entries.len() > MAX_HISTORY {
            let overflow = self.entries.len() - MAX_HISTORY;
            self.entries.drain(..overflow);
        }
        self.index = self.entries.len() - 1;
        true
    }

    pub(crate) fn step_back(&mut self, mut is_valid: impl FnMut(&NavEntry) -> bool) -> Option<NavEntry> {
        if self.entries.is_empty() {
            return None;
        }
        let cur = self.index.min(self.entries.len() - 1);
        let mut idx = cur;
        while idx > 0 {
            idx -= 1;
            if let Some(entry) = self.entries.get(idx)
                && is_valid(entry)
            {
                self.index = idx;
                return Some(entry.clone());
            }
        }
        None
    }

    pub(crate) fn step_forward(
        &mut self,
        mut is_valid: impl FnMut(&NavEntry) -> bool,
    ) -> Option<NavEntry> {
        if self.entries.is_empty() {
            return None;
        }
        let cur = self.index.min(self.entries.len() - 1);
        let mut idx = cur + 1;
        while idx < self.entries.len() {
            if let Some(entry) = self.entries.get(idx)
                && is_valid(entry)
            {
                self.index = idx;
                return Some(entry.clone());
            }
            idx += 1;
        }
        None
    }

    pub(crate) fn prune_views(&mut self, removed: &[String]) -> bool {
        if self.entries.is_empty() || removed.is_empty() {
            return false;
        }
        let old_len = self.entries.len();
        let cur = self.index.min(old_len - 1);
        let mut new_index = 0usize;
        let mut kept = Vec::with_capacity(old_len);
        for (idx, entry) in self.entries.drain(..).enumerate() {
            if removed.iter().any(|view| view == &entry.active_view) {
                continue;
            }
            if idx <= cur {
                new_index = kept.len();
            }
            kept.push(entry);
        }
        let changed = kept.len() != old_len;
        self.entries = kept;
        self.index = if self.entries.is_empty() {
            0
        } else {
            new_index.min(self.entries.len() - 1)
        };
        changed
    }
}

pub(crate) async fn load<H: Host>(host: &H) -> Result<NavHistory, HostError> {
    let request = KvGetReq {
        namespace: NAMESPACE.to_owned(),
        key: NAV_HISTORY_KEY.to_owned(),
    };
    let response: KvGetRes = call_json(host, services::STORAGE, "kv_get", &request).await?;
    match response.value {
        Some(value) => Ok(serde_json::from_value(value).unwrap_or_default()),
        None => Ok(NavHistory::default()),
    }
}

pub(crate) async fn save<H: Host>(host: &H, history: &NavHistory) -> Result<(), HostError> {
    let request = KvPutReq {
        namespace: NAMESPACE.to_owned(),
        key: NAV_HISTORY_KEY.to_owned(),
        value: encode(history)?,
    };
    call_void(host, services::STORAGE, "kv_put", &request).await
}

pub(crate) async fn record_transition<H: Host>(
    host: &H,
    before: &StudioState,
    after: &StudioState,
) -> Result<(), HostError> {
    let mut history = load(host).await.unwrap_or_default();
    let mut changed = history.record(NavEntry::from_studio(before));
    changed |= history.record(NavEntry::from_studio(after));
    if changed {
        save(host, &history).await?;
    }
    Ok(())
}

pub(crate) async fn sync_from_storage<H: Host>(host: &H) -> Result<(), HostError> {
    let studio = load_studio(host).await?;
    let mut history = load(host).await.unwrap_or_default();
    if history.record(NavEntry::from_studio(&studio)) {
        save(host, &history).await?;
    }
    Ok(())
}

pub(crate) async fn prune_views<H: Host>(host: &H, removed: &[String]) -> Result<(), HostError> {
    let mut history = load(host).await.unwrap_or_default();
    if history.prune_views(removed) {
        save(host, &history).await?;
    }
    Ok(())
}

pub(crate) async fn step<H: Host>(
    host: &H,
    studio: &mut StudioState,
    forward: bool,
) -> Result<Option<NavEntry>, HostError> {
    let mut history = load(host).await.unwrap_or_default();
    let synced = history.record(NavEntry::from_studio(studio));
    let valid_views = load_valid_views(host).await;
    let valid_sessions = load_valid_sessions(host, &history).await;
    let is_valid = |entry: &NavEntry| {
        valid_views.contains(&entry.active_view)
            && match (&entry.selected_session_id, &valid_sessions) {
                (Some(id), Some(existing)) => existing.contains(id),
                _ => true,
            }
    };
    let target = if forward {
        history.step_forward(is_valid)
    } else {
        history.step_back(is_valid)
    };
    if let Some(entry) = target {
        entry.apply_to(studio);
        save(host, &history).await?;
        return Ok(Some(entry));
    }
    if synced {
        save(host, &history).await?;
    }
    Ok(None)
}

async fn load_valid_views<H: Host>(host: &H) -> BTreeSet<String> {
    let mut views: BTreeSet<String> = BUILTIN_VIEWS.iter().map(|v| (*v).to_owned()).collect();
    if let Ok(ext) = extensions::list_extensions(host).await {
        for item in ext.views {
            if !item.slot.trim().is_empty() {
                views.insert(item.id);
            }
        }
    }
    views
}

async fn load_valid_sessions<H: Host>(
    host: &H,
    history: &NavHistory,
) -> Option<BTreeSet<String>> {
    if !history
        .entries
        .iter()
        .any(|entry| entry.selected_session_id.is_some())
    {
        return None;
    }
    let res: ListSessionsRes =
        call_json(host, services::SESSION, "list_sessions", &json!({})).await.ok()?;
    Some(res.sessions.into_iter().map(|s| s.id).collect())
}
