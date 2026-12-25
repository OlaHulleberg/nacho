use nacho_contracts::agent::{AgentSource, ModelNotices};
use nacho_contracts::services;
use nacho_contracts::storage::{KvComparePutReq, KvGetReq, KvGetRes, KvPutReq};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::host::{Host, HostError, call_json, decode, encode};

const NAMESPACE: &str = "orchestration_mailbox";

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Message {
    pub agent: Option<AgentSource>,
    pub message: String,
}

#[derive(Default, Deserialize, Serialize)]
struct Inbox {
    messages: Vec<Message>,
    wake_pending: bool,
}

#[derive(Deserialize)]
pub(crate) struct Delivery {
    pub thread_id: String,
    #[serde(flatten)]
    pub mail: Message,
}

async fn load(host: &impl Host, session_id: &str) -> Result<Option<Value>, HostError> {
    let req = KvGetReq {
        namespace: NAMESPACE.to_owned(),
        key: session_id.to_owned(),
    };
    let res: KvGetRes = call_json(host, services::STORAGE, "kv_get", &req).await?;
    Ok(res.value)
}

async fn update<T>(
    host: &impl Host,
    session_id: &str,
    change: impl Fn(&mut Inbox) -> T,
) -> Result<T, HostError> {
    for _ in 0..32 {
        let expected = load(host, session_id).await?;
        let mut inbox = match &expected {
            Some(value) => Inbox::deserialize(value)
                .map_err(|error| HostError::new("mailbox_decode", error.to_string()))?,
            None => Inbox::default(),
        };
        let result = change(&mut inbox);
        let req = KvComparePutReq {
            expected,
            write: KvPutReq {
                namespace: NAMESPACE.to_owned(),
                key: session_id.to_owned(),
                value: encode(&inbox)?,
            },
        };
        if call_json(host, services::STORAGE, "kv_compare_put", &req).await? {
            return Ok(result);
        }
    }
    Err(HostError::new("conflict", "Mailbox changed during delivery"))
}

pub(crate) async fn post(host: &impl Host, delivery: Delivery) -> Result<Option<String>, HostError> {
    let id = &delivery.thread_id;
    let busy = crate::tasks::followup_task_busy(host, id).await?;
    let count = update(host, id, |inbox| {
        inbox.messages.push(delivery.mail.clone());
        inbox.wake_pending = true;
        inbox.messages.len()
    })
    .await?;
    if busy || crate::runtime::session_waiting_approval(host, id).await {
        return Ok(None);
    }
    Ok(Some(reminder(count)))
}

pub(crate) async fn wake_pending(host: &impl Host, session_id: &str) -> Result<bool, HostError> {
    Ok(load(host, session_id)
        .await?
        .is_some_and(|inbox| inbox["wake_pending"] == true))
}

pub(crate) async fn rearm_wake(host: &impl Host, session_id: &str) -> Result<(), HostError> {
    update(host, session_id, |inbox| {
        inbox.wake_pending = !inbox.messages.is_empty();
    })
    .await
}

pub(crate) async fn claim_wake(host: &impl Host, session_id: &str) -> Result<Option<String>, HostError> {
    update(host, session_id, |inbox| {
        std::mem::take(&mut inbox.wake_pending).then(|| reminder(inbox.messages.len()))
    })
    .await
}

pub(crate) async fn read(host: &impl Host, session_id: &str) -> Result<Vec<Message>, HostError> {
    update(host, session_id, |inbox| std::mem::take(inbox).messages).await
}

fn reminder(count: usize) -> String {
    let noun = if count == 1 { "message" } else { "messages" };
    format!("You have {count} unread {noun} in your mailbox. Use read_mailbox when ready.")
}

pub(crate) async fn notice(host: &impl Host, session_id: &str) -> Option<String> {
    let stored = load(host, session_id).await.ok()??;
    let count = stored["messages"].as_array()?.len();
    (count > 0).then(|| reminder(count))
}

pub(crate) async fn add_notice(host: &impl Host, input: Value) -> Result<Value, HostError> {
    let mut payload: ModelNotices = decode(input)?;
    if let Some(text) = notice(host, &payload.session_id).await {
        payload.notices.push(text);
    }
    if let Some(text) = crate::tasks::completion_reminder(host, &payload.session_id).await {
        payload.notices.push(text);
    }
    encode(&payload)
}
