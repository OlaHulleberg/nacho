use nacho_contracts::services;
use nacho_contracts::session::{GetSessionReq, GetSessionRes};
use nacho_contracts::storage::{KvGetReq, KvGetRes, KvMutation, KvPutReq};
use nacho_contracts::ui::{UiActionRes, UiActionTarget};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::api::done;
use crate::host::{Host, HostError, call_json, call_void, decode, encode};
use crate::manifest::{ID, SERVICE};
use crate::state::{self, NAMESPACE, NAV_HISTORY_KEY, StudioState};

const MAX_HISTORY: usize = 50;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct NavEntry {
    view: String,
    session_id: Option<String>,
    settings_tab: Option<String>,
}

impl From<&StudioState> for NavEntry {
    fn from(studio: &StudioState) -> Self {
        Self {
            view: studio.active_view.clone(),
            session_id: (studio.active_view == state::CHAT)
                .then(|| studio.selected_session_id.clone())
                .flatten(),
            settings_tab: (studio.active_view == "settings")
                .then(|| state::normalize_settings_tab(&studio.settings_tab).to_owned()),
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct NavHistory {
    current: Option<NavEntry>,
    back: Vec<NavEntry>,
    forward: Vec<NavEntry>,
}

impl NavHistory {
    fn observe(&mut self, entry: NavEntry) -> bool {
        if self.current.as_ref() == Some(&entry) {
            return false;
        }
        if let Some(old) = self.current.replace(entry) {
            if self.back.last() != Some(&old) {
                self.back.push(old);
                if self.back.len() > MAX_HISTORY {
                    self.back.remove(0);
                }
            }
            self.forward.clear();
        }
        true
    }

    async fn advance(
        &mut self,
        host: &impl Host,
        forward: bool,
        studio: &mut StudioState,
    ) -> Result<bool, HostError> {
        let (source, opposite) = if forward {
            (&mut self.forward, &mut self.back)
        } else {
            (&mut self.back, &mut self.forward)
        };
        while let Some(mut target) = source.pop() {
            if let Some(tab) = &mut target.settings_tab {
                *tab = state::normalize_settings_tab(tab).to_owned();
            }
            if self.current.as_ref() == Some(&target) || !valid(host, &target).await? {
                continue;
            }
            studio.navigate(&target.view);
            studio.clear_view_state();
            if target.view == state::CHAT {
                studio.selected_session_id.clone_from(&target.session_id);
            }
            if let Some(tab) = &target.settings_tab {
                studio.settings_tab.clone_from(tab);
            }
            if let Some(old) = self.current.replace(target) {
                opposite.push(old);
            }
            return Ok(true);
        }
        Ok(false)
    }
}

async fn valid(host: &impl Host, entry: &NavEntry) -> Result<bool, HostError> {
    let Some(id) = &entry.session_id else {
        return Ok(true);
    };
    let req = GetSessionReq { id: id.clone() };
    match call_json(host, services::SESSION, "get_session", &req).await {
        Ok(GetSessionRes { session }) => Ok(session.is_some_and(|s| !s.archived)),
        Err(error) if error.code == "service_not_found" => Ok(true),
        Err(error) => Err(error),
    }
}

async fn load(host: &impl Host) -> Result<NavHistory, HostError> {
    let req = KvGetReq {
        namespace: NAMESPACE.into(),
        key: NAV_HISTORY_KEY.into(),
    };
    let res: KvGetRes = call_json(host, services::STORAGE, "kv_get", &req).await?;
    Ok(res.value.map(decode).transpose()?.unwrap_or_default())
}

async fn save(host: &impl Host, history: &NavHistory) -> Result<(), HostError> {
    let req = KvPutReq {
        namespace: NAMESPACE.into(),
        key: NAV_HISTORY_KEY.into(),
        value: encode(history)?,
    };
    call_void(
        host,
        services::STORAGE,
        "kv_put",
        &KvMutation::ephemeral(req),
    )
    .await
}

pub(crate) async fn record_transition(
    host: &impl Host,
    before: NavEntry,
    studio: &StudioState,
) -> Result<(), HostError> {
    let mut history = load(host).await?;
    history.observe(before);
    history.observe(studio.into());
    persist(host, &history, studio).await
}

async fn persist(
    host: &impl Host,
    history: &NavHistory,
    studio: &StudioState,
) -> Result<(), HostError> {
    state::save(host, studio).await?;
    save(host, history).await?;
    state::emit_updated(host).await
}

pub(crate) async fn reconcile(
    host: &impl Host,
    studio: &StudioState,
) -> Result<NavHistory, HostError> {
    let mut history = load(host).await?;
    if history.observe(studio.into()) {
        save(host, &history).await?;
    }
    Ok(history)
}

pub(crate) async fn forget(
    host: &impl Host,
    removed: &[String],
    studio: &StudioState,
) -> Result<(), HostError> {
    let mut history = load(host).await?;
    history.back.retain(|entry| !removed.contains(&entry.view));
    history
        .forward
        .retain(|entry| !removed.contains(&entry.view));
    if history
        .current
        .as_ref()
        .is_some_and(|entry| removed.contains(&entry.view))
    {
        history.current = Some(studio.into());
    }
    save(host, &history).await
}

pub(crate) async fn step(host: &impl Host, forward: bool) -> Result<UiActionRes, HostError> {
    let mut studio = state::load(host).await?;
    let mut history = load(host).await?;
    history.observe((&studio).into());
    let navigated = history.advance(host, forward, &mut studio).await?
        || (!forward && fallback_chat(&mut history, &mut studio));
    if navigated {
        persist(host, &history, &studio).await?;
    } else {
        save(host, &history).await?;
        state::emit_updated(host).await?;
    }
    Ok(done(
        json!({"navigated": navigated, "active_view": studio.active_view, "selected_session_id":studio.selected_session_id}),
    ))
}

fn fallback_chat(history: &mut NavHistory, studio: &mut StudioState) -> bool {
    if studio.active_view == state::CHAT {
        return false;
    }
    studio.navigate(state::CHAT);
    studio.clear_view_state();
    if let Some(old) = history.current.replace((&*studio).into()) {
        history.forward.push(old);
        if history.forward.len() > MAX_HISTORY {
            history.forward.remove(0);
        }
    }
    true
}

fn target(action: &str) -> UiActionTarget {
    UiActionTarget {
        service: SERVICE.into(),
        plugin_id: ID.into(),
        action_id: action.into(),
        payload: json!({}),
    }
}

pub(crate) fn back_target(history: &NavHistory) -> Option<UiActionTarget> {
    (!history.back.is_empty()).then(|| target("back"))
}

pub(crate) fn forward_target(history: &NavHistory) -> Option<UiActionTarget> {
    (!history.forward.is_empty()).then(|| target("forward"))
}
