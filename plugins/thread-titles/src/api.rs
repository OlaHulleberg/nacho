use nacho_contracts::services;
use nacho_contracts::session::{
    GetEventsRes, GetSessionRes, SessionEvent, SetTitleReq, SetTitleRes, TitleSource,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, decode, encode};
use crate::manifest::{ID, SHELL, SLOT, SURFACE, UI_SERVICE};
use crate::{activity, generate, models, settings, ui};

pub(crate) async fn mount(host: &impl Host) {
    let section = json!({
        "id":"thread-titles", "plugin_id":ID, "label":"Thread Titles",
        "icon":"message-square", "slot":SLOT, "order":55
    });
    let provider = json!({
        "id": SURFACE, "plugin_id": ID, "service": UI_SERVICE,
        "slot": SLOT, "priority": 100, "scoped_invalidation": true
    });
    if host
        .call(SHELL, "register_slot_provider", provider)
        .await
        .is_ok()
    {
        let _ = host.call(SHELL, "register_settings_section", section).await;
    }
}

pub(crate) async fn unmount(host: &impl Host) {
    let _ = host
        .call(SHELL, "unregister_plugin", json!({"plugin_id":ID}))
        .await;
}

pub(crate) async fn dispatch(
    host: &impl Host,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    match (service, method) {
        (services::THREAD_TITLES, "activity") => {
            encode(&activity::read(host, input["session_id"].as_str()).await)
        }
        (services::THREAD_TITLES, "regenerate") => {
            let id = input["session_id"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| HostError::new("invalid_input", "Missing thread"))?;
            rename(host, id, None).await
        }
        (UI_SERVICE, "render_ui") => {
            let prefs = settings::load(host).await?;
            let state = models::load(host).await.ok();
            encode(&ui::surface(&prefs, state.as_ref()))
        }
        (UI_SERVICE, "ui_action") => settings::apply(host, decode(input)?).await,
        _ => Err(HostError::new(
            "unknown_method",
            "Unknown thread title action",
        )),
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Trigger {
    session_id: String,
    seq: u64,
}

pub(crate) fn trigger(body: &[u8]) -> Option<Trigger> {
    #[derive(Deserialize)]
    struct Event<'a> {
        kind: &'a str,
        #[serde(default)]
        replayed: bool,
        session_id: String,
        seq: u64,
    }
    let event: Event = serde_json::from_slice(body).ok()?;
    (!event.replayed && event.kind == "user_message").then_some(Trigger {
        session_id: event.session_id,
        seq: event.seq,
    })
}

pub(crate) async fn automatic(host: &impl Host, trigger: Trigger) -> Result<Value, HostError> {
    rename(host, &trigger.session_id, Some(trigger.seq)).await
}

async fn rename(host: &impl Host, id: &str, seq: Option<u64>) -> Result<Value, HostError> {
    let prefs = settings::load(host).await?;
    if seq.is_some() && prefs.mode == settings::Mode::Off {
        return Ok(Value::Null);
    }
    let res: GetSessionRes =
        call_json(host, services::SESSION, "get_session", &json!({"id":id})).await?;
    let session = res
        .session
        .filter(|s| !s.is_subagent())
        .ok_or_else(|| HostError::new("missing_thread", "Thread unavailable"))?;
    if seq.is_some() && session.title_source != TitleSource::Seed {
        return Ok(Value::Null);
    }
    let first = first_message(host, id).await?;
    if seq.is_some() && first.as_ref().map(|event| event.seq) != seq {
        return Ok(Value::Null);
    }
    let content = first
        .as_ref()
        .and_then(|event| event.payload["content"].as_str())
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| HostError::new("empty_thread", "No first message"))?;
    let Some(guard) = activity::begin(host, id, &session.title).await else {
        return Ok(Value::Null);
    };
    let result = async {
        let title = generate::title(host, &prefs, content).await?;
        guard.candidate(&title).await?;
        commit(host, &session, seq.is_some(), title).await
    }
    .await;
    guard
        .finish(result.as_ref().is_ok_and(|(_, changed)| *changed))
        .await;
    result.map(|(output, _)| output)
}

async fn commit(
    host: &impl Host,
    session: &nacho_contracts::session::SessionMeta,
    automatic: bool,
    title: String,
) -> Result<(Value, bool), HostError> {
    let request = SetTitleReq {
        id: session.id.clone(),
        title,
        source: TitleSource::Auto,
        only_if_not_manual: automatic,
        expected_title: Some(session.title.clone()),
    };
    let result: SetTitleRes = call_json(host, services::SESSION, "set_title", &request).await?;
    let confirmed = result.updated
        && result.session.as_ref().is_some_and(|written| {
            written.id == session.id
                && written.title == request.title
                && written.title_source == TitleSource::Auto
        });
    if !confirmed && !automatic {
        return Err(HostError::new("title_failed", "Thread unavailable"));
    }
    Ok((
        encode(&result)?,
        confirmed && request.title != session.title,
    ))
}

async fn first_message(host: &impl Host, id: &str) -> Result<Option<SessionEvent>, HostError> {
    let mut after = 0;
    loop {
        let request = json!({"session_id":id, "after_seq":after, "limit":16});
        let page: GetEventsRes = call_json(host, services::SESSION, "get_events", &request).await?;
        let Some(last) = page.events.last().filter(|event| event.seq > after) else {
            return Ok(None);
        };
        after = last.seq;
        if let Some(event) = page
            .events
            .into_iter()
            .find(|event| event.kind == "user_message")
        {
            return Ok(Some(event));
        }
    }
}
