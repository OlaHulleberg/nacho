use std::collections::BTreeMap;

use nacho_contracts::session::{TitleActivity, TitleActivityRes, TitlePhase};
use nacho_contracts::{services, topics};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::host::{Host, HostError, decode};
use crate::manifest::ID;

pub(crate) const EXPIRE: &str = "thread_titles.expire";
const GENERATING_MS: u64 = 60_000;
const APPLIED_MS: u64 = 2_000;

#[derive(Default, Serialize, Deserialize)]
struct State {
    epoch: u64,
    sequence: u64,
    sessions: BTreeMap<String, TitleActivity>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Operation {
    epoch: u64,
    id: String,
    token: String,
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn now() -> u64 {
    wasm_bindgen_futures::js_sys::Date::now() as u64
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn now() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn key() -> Value {
    json!({"namespace":"thread_title_activity","key":"local","ephemeral":true})
}

async fn load(host: &impl Host) -> Result<(State, Value), HostError> {
    let mut response = host.call(services::STORAGE, "kv_get", key()).await?;
    let raw = response["value"].take();
    Ok((
        decode::<Option<State>>(raw.clone())?.unwrap_or_default(),
        raw,
    ))
}

async fn change<T>(
    host: &impl Host,
    edit: impl Fn(&mut State) -> Option<T>,
) -> Result<Option<T>, HostError> {
    for _ in 0..16 {
        let (mut state, expected) = load(host).await?;
        let Some(out) = edit(&mut state) else {
            return Ok(None);
        };
        let mut req = key();
        req["expected"] = expected;
        req["value"] = json!(state);
        if host.call(services::STORAGE, "kv_compare_put", req).await? == true {
            return Ok(Some(out));
        }
    }
    Err(HostError::new(
        "conflict",
        "Activity changed too frequently",
    ))
}

pub(crate) async fn reset(host: &impl Host, owner: Option<u64>) -> u64 {
    let result = change(host, |state| {
        if owner.is_some_and(|epoch| epoch != state.epoch) {
            return None;
        }
        state.epoch = now().max(state.epoch + 1);
        Some((state.epoch, std::mem::take(&mut state.sessions)))
    })
    .await;
    let Ok(Some((epoch, sessions))) = result else {
        return 0;
    };
    for id in sessions.keys() {
        notify(host, id).await;
    }
    epoch
}

pub(crate) async fn read(host: &impl Host, id: Option<&str>) -> TitleActivityRes {
    let (mut state, _) = load(host).await.unwrap_or_default();
    let time = now();
    state
        .sessions
        .retain(|key, a| a.expires_at_ms > time && id.is_none_or(|id| key == id));
    TitleActivityRes {
        sessions: state.sessions,
    }
}

async fn notify(host: &impl Host, id: &str) {
    let _ = host
        .emit(
            topics::UI_UPDATED,
            json!({"kind":"session_title","session_id":id}),
        )
        .await;
}

async fn publish(host: &impl Host, op: &Operation, delay: u64) {
    notify(host, &op.id).await;
    let req = json!({
        "owner_plugin_id":ID, "topic":EXPIRE, "delay_ms":delay, "payload":op,
        "timer_id":format!("{ID}-{}",op.token)
    });
    let _ = host.call(services::TIMER, "schedule", req).await;
}

pub(crate) async fn begin<'a, H: Host>(
    host: &'a H,
    id: &str,
    original: &str,
) -> Option<Guard<'a, H>> {
    let result = change(host, |state| {
        let time = now();
        state.sessions.retain(|_, a| a.expires_at_ms > time);
        if state
            .sessions
            .get(id)
            .is_some_and(|a| a.phase == TitlePhase::Generating)
        {
            return None;
        }
        state.sequence += 1;
        let token = format!("{:x}-{:x}", state.epoch, state.sequence);
        state.sessions.insert(
            id.into(),
            TitleActivity {
                token: token.clone(),
                phase: TitlePhase::Generating,
                original_title: original.into(),
                candidate_title: None,
                expires_at_ms: time + GENERATING_MS,
            },
        );
        Some(Operation {
            epoch: state.epoch,
            id: id.into(),
            token,
        })
    })
    .await;
    let operation = match result {
        Ok(None) => return None,
        Ok(op) => op,
        Err(_) => None,
    };
    let guard = Guard { host, operation };
    if let Some(op) = &guard.operation {
        publish(host, op, GENERATING_MS).await;
    }
    Some(guard)
}

impl Operation {
    fn owned<'a>(&self, state: &'a mut State) -> Option<&'a mut TitleActivity> {
        if state.epoch != self.epoch {
            return None;
        }
        state
            .sessions
            .get_mut(&self.id)
            .filter(|a| a.token == self.token)
    }

    async fn candidate(&self, host: &impl Host, title: &str) -> bool {
        let result = change(host, |state| {
            let entry = self.owned(state)?;
            entry.candidate_title = Some(title.into());
            Some(())
        })
        .await;
        !matches!(result, Ok(None))
    }

    pub(crate) async fn finish(&self, host: &impl Host, applied: bool) {
        let result = change(host, |state| {
            let entry = self.owned(state)?;
            if entry.phase != TitlePhase::Generating {
                return None;
            }
            if applied && entry.candidate_title.is_some() && entry.expires_at_ms > now() {
                entry.phase = TitlePhase::Applied;
                entry.expires_at_ms = now() + APPLIED_MS;
                Some(true)
            } else {
                state.sessions.remove(&self.id);
                Some(false)
            }
        })
        .await;
        match result {
            Ok(Some(true)) => publish(host, self, APPLIED_MS).await,
            Ok(Some(false)) => {
                notify(host, &self.id).await;
                let req = json!({"timer_id":format!("{ID}-{}", self.token)});
                let _ = host.call(services::TIMER, "cancel", req).await;
            }
            _ => {}
        }
    }

    pub(crate) async fn expire(&self, host: &impl Host) {
        let result = change(host, |state| {
            if self.owned(state)?.expires_at_ms > now() {
                return None;
            }
            state.sessions.remove(&self.id)
        })
        .await;
        if let Ok(Some(_)) = result {
            notify(host, &self.id).await;
        }
    }
}

pub(crate) struct Guard<'a, H: Host> {
    host: &'a H,
    operation: Option<Operation>,
}

impl<H: Host> Guard<'_, H> {
    pub(crate) async fn candidate(&self, title: &str) -> Result<(), HostError> {
        if let Some(op) = &self.operation
            && !op.candidate(self.host, title).await
        {
            return Err(HostError::new("title_failed", "Operation superseded"));
        }
        Ok(())
    }

    pub(crate) async fn finish(mut self, applied: bool) {
        if let Some(op) = &self.operation {
            op.finish(self.host, applied).await;
            self.operation = None;
        }
    }
}

impl<H: Host> Drop for Guard<'_, H> {
    fn drop(&mut self) {
        if let Some(op) = self.operation.take() {
            self.host.cancel(op);
        }
    }
}
