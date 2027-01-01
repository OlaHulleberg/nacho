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
        skip_view: Option<&str>,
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
            if skip_view.is_some_and(|view| target.view == view)
                || self.current.as_ref() == Some(&target)
                || !valid(host, &target).await?
            {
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

pub(crate) async fn back(
    host: &impl Host,
    payload: &serde_json::Value,
) -> Result<UiActionRes, HostError> {
    let skip_view = state::payload_string(payload, "exit_view");
    step_with_skip(host, false, skip_view.as_deref()).await
}

pub(crate) async fn exit_view(
    host: &impl Host,
    payload: &serde_json::Value,
) -> Result<UiActionRes, HostError> {
    let studio = state::load(host).await?;
    let view = state::payload_string(payload, "view").unwrap_or(studio.active_view);
    step_with_skip(host, false, Some(&view)).await
}

pub(crate) async fn step(host: &impl Host, forward: bool) -> Result<UiActionRes, HostError> {
    step_with_skip(host, forward, None).await
}

async fn step_with_skip(
    host: &impl Host,
    forward: bool,
    skip_view: Option<&str>,
) -> Result<UiActionRes, HostError> {
    let mut studio = state::load(host).await?;
    let mut history = load(host).await?;
    history.observe((&studio).into());
    let navigated = history.advance(host, forward, skip_view, &mut studio).await?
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::HostFuture;
    use serde_json::Value;
    use std::future::Future;
    use std::sync::Mutex;
    use std::task::{Context, Poll, Waker};

    #[derive(Default)]
    struct Memory(Mutex<Value>);

    impl Host for Memory {
        fn call<'a>(
            &'a self,
            _: &'a str,
            method: &'a str,
            input: Value,
        ) -> HostFuture<'a, Result<Value, HostError>> {
            Box::pin(async move {
                let mut kv = self.0.lock().unwrap();
                let key = input["key"].as_str().unwrap_or_default();
                match method {
                    "kv_get" => Ok(json!({"value": kv[key]})),
                    "kv_put" => {
                        kv[key] = input["value"].clone();
                        Ok(Value::Null)
                    }
                    "get_session" => Err(HostError::new("service_not_found", services::SESSION)),
                    _ => panic!("unexpected method {method}"),
                }
            })
        }

        fn emit<'a>(&'a self, _: &'a str, _: Value) -> HostFuture<'a, Result<(), HostError>> {
            Box::pin(async { Ok(()) })
        }
    }

    fn ready<F: Future>(task: F) -> F::Output {
        let mut task = std::pin::pin!(task);
        let mut cx = Context::from_waker(Waker::noop());
        loop {
            if let Poll::Ready(value) = task.as_mut().poll(&mut cx) {
                return value;
            }
        }
    }

    fn page(view: &str, id: &str, tab: &str) -> StudioState {
        StudioState {
            active_view: view.into(),
            selected_session_id: Some(id.into()),
            settings_tab: tab.into(),
            ..Default::default()
        }
    }

    #[test]
    fn exit_settings_skips_previous_settings_pages_and_returns_to_prior_view() {
        ready(async {
            let host = &Memory::default();
            let pages = [
                page("chat", "thread-a", "general"),
                page("settings", "thread-a", "__index"),
                page("settings", "thread-a", "general"),
                page("settings", "thread-a", "__index"),
            ];
            reconcile(host, &pages[0]).await.unwrap();
            for pair in pages.windows(2) {
                record_transition(host, (&pair[0]).into(), &pair[1])
                    .await
                    .unwrap();
            }
            let res = back(host, &json!({"exit_view": "settings"})).await.unwrap();
            assert_eq!(res.data["navigated"], true);
            assert_eq!(res.data["active_view"], "chat");
            assert_eq!(res.data["selected_session_id"], "thread-a");
        });
    }

    #[test]
    fn exit_settings_on_cold_boot_falls_back_to_chat() {
        ready(async {
            let host = &Memory::default();
            let pages = [
                page("settings", "thread-a", "__index"),
                page("settings", "thread-a", "workspaces"),
                page("settings", "thread-a", "__index"),
            ];
            reconcile(host, &pages[0]).await.unwrap();
            for pair in pages.windows(2) {
                record_transition(host, (&pair[0]).into(), &pair[1])
                    .await
                    .unwrap();
            }
            let res = back(host, &json!({"exit_view": "settings"})).await.unwrap();
            assert_eq!(res.data["navigated"], true);
            assert_eq!(res.data["active_view"], "chat");
        });
    }
}
