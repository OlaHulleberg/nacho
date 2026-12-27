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
    #[serde(default)]
    claimed_at_ms: Option<u64>,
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
    crate::tasks::timers::reconcile(host).await;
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
        std::mem::take(&mut inbox.wake_pending).then(|| {
            inbox.claimed_at_ms = Some(host.now_ms());
            reminder(inbox.messages.len())
        })
    })
    .await
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct ReadArgs {
    limit: Option<usize>,
    max_chars: Option<usize>,
    max_bytes: Option<usize>,
    full: bool,
    peek: bool,
}

#[derive(Serialize)]
pub(crate) struct ReadMailboxRes {
    pub remaining: usize,
    page: MailPage,
    pub messages: Vec<Message>,
}

#[derive(Serialize)]
struct MailPage {
    returned: usize,
    truncated: bool,
    omitted_chars: usize,
    bytes: usize,
    budget_bytes: Option<usize>,
}

pub(crate) async fn read_page(
    host: &impl Host,
    session_id: &str,
    args: ReadArgs,
) -> Result<ReadMailboxRes, HostError> {
    update(host, session_id, |inbox| inbox.read_page(&args)).await
}

impl Inbox {
    fn read_page(&mut self, args: &ReadArgs) -> ReadMailboxRes {
        use crate::limits::{
            DEFAULT_MAX_BYTES, MAILBOX_DEFAULT_LIMIT, MAILBOX_DEFAULT_MAX_CHARS, MAILBOX_MAX_LIMIT,
            truncate,
        };
        let count = args
            .limit
            .unwrap_or(MAILBOX_DEFAULT_LIMIT)
            .clamp(1, MAILBOX_MAX_LIMIT);
        let mut budget = nacho_sdk::output::ArrayBudget::new(if args.full {
            0
        } else {
            args.max_bytes.unwrap_or(DEFAULT_MAX_BYTES)
        });
        let mut messages = Vec::new();
        let mut omitted_chars = 0;
        for mut mail in self.messages.iter().take(count).cloned() {
            let cut = if args.full {
                0
            } else {
                truncate(
                    &mut mail.message,
                    args.max_chars.unwrap_or(MAILBOX_DEFAULT_MAX_CHARS),
                )
            };
            if !budget.include(&mail, false) {
                break;
            }
            messages.push(mail);
            if cut > 0 {
                omitted_chars = cut;
                break;
            }
        }
        let returned = messages.len();
        let truncated = omitted_chars > 0 || returned < self.messages.len();
        if !args.peek {
            self.messages
                .drain(..returned - usize::from(omitted_chars > 0));
        }
        self.wake_pending = !self.messages.is_empty();
        ReadMailboxRes {
            remaining: self.messages.len(),
            page: MailPage {
                returned,
                truncated,
                omitted_chars,
                bytes: budget.bytes,
                budget_bytes: budget.limit,
            },
            messages,
        }
    }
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

pub(crate) async fn complete(host: &impl Host, id: &str) -> Result<(), HostError> {
    update(host, id, |inbox| inbox.claimed_at_ms = None).await
}

pub(crate) async fn recover(host: &impl Host, id: &str) -> Result<bool, HostError> {
    let Some(raw) = load(host, id).await? else {
        return Ok(false);
    };
    let inbox: Inbox = decode(raw)?;
    if inbox.messages.is_empty() || (!inbox.wake_pending && inbox.claimed_at_ms.is_none()) {
        return Ok(false);
    }
    if inbox
        .claimed_at_ms
        .is_some_and(|start| host.now_ms().saturating_sub(start) < 10_000)
        || !matches!(
            crate::runtime::try_is_session_running(host, id).await,
            Ok(false)
        )
        || crate::runtime::session_waiting_approval(host, id).await
    {
        return Ok(true);
    }
    if !inbox.wake_pending {
        rearm_wake(host, id).await?;
    }
    host.spawn_call(
        services::ORCHESTRATION.into(),
        "_execute_thread_turn".into(),
        encode(&crate::threads::ExecuteThreadTurnReq {
            thread_id: id.into(),
            mailbox_wake: true,
            ..Default::default()
        })?,
    );
    Ok(true)
}
