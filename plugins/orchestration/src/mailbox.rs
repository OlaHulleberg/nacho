use crate::host::{Host, HostError, decode, encode};
use nacho_contracts::{
    agent::{AgentSource, ModelNotices},
    channels::{ChannelInboxRes, ChannelKind, ChannelNoticeSource},
    services,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Message {
    pub agent: Option<AgentSource>,
    pub message: String,
}

async fn command(h: &impl Host, id: &str, method: &str) -> Result<Value, HostError> {
    h.call(services::CHANNELS, method, json!({"session_id":id}))
        .await
}
pub(crate) async fn wake_pending(h: &impl Host, id: &str) -> Result<bool, HostError> {
    let _ = command(h, id, "migrate").await;
    Ok(command(h, id, "pending").await.unwrap_or_default() == true)
}
pub(crate) async fn rearm_wake(h: &impl Host, id: &str) -> Result<(), HostError> {
    let _ = command(h, id, "rearm").await;
    Ok(())
}
pub(crate) async fn complete(h: &impl Host, id: &str) -> Result<(), HostError> {
    command(h, id, "complete").await?;
    Ok(())
}
pub(crate) async fn claim_wake(
    h: &impl Host,
    id: &str,
) -> Result<Option<ChannelNoticeSource>, HostError> {
    decode(command(h, id, "claim").await?)
}
pub(crate) fn prompt(n: &ChannelNoticeSource) -> String {
    let tool = match n.kind {
        ChannelKind::Direct => "read_mailbox",
        ChannelKind::Swarm => "swarm_read",
        _ => "channels_read with advance_cursor=true",
    };
    format!(
        "{} unread in {} ({}). Use {tool} to read and respond.",
        n.unread_count, n.title, n.channel_id
    )
}
pub(crate) async fn notify(h: &impl Host, id: &str) -> Result<Value, HostError> {
    crate::tasks::timers::channel(h, id).await;
    if id.is_empty()
        || h.has_scheduled_turn(id)
        || crate::runtime::is_session_running(h, id).await
        || crate::runtime::session_waiting_approval(h, id).await
    {
        return Ok(Value::Null);
    }
    let wake = crate::threads::ExecuteThreadTurnReq {
        thread_id: id.into(),
        mailbox_wake: true,
        ..Default::default()
    };
    h.spawn_call(
        services::ORCHESTRATION.into(),
        "_execute_thread_turn".into(),
        encode(&wake)?,
    );
    Ok(Value::Null)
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
    id: &str,
    args: ReadArgs,
) -> Result<ReadMailboxRes, HostError> {
    command(host, id, "migrate").await?;
    let limit = args
        .limit
        .unwrap_or(crate::limits::MAILBOX_DEFAULT_LIMIT)
        .clamp(1, crate::limits::MAILBOX_MAX_LIMIT);
    let zone = crate::threads::zone(host, id).await?;
    let mut req = json!({"session_id":id,"zone_id":zone,"kind":ChannelKind::Direct,"limit":limit,"advance_cursor":false});
    let inbox: ChannelInboxRes =
        decode(host.call(services::CHANNELS, "inbox", req.clone()).await?)?;
    let mut expected: Vec<_> = inbox
        .entries
        .iter()
        .map(|e| (e.message.channel_id.clone(), e.message.seq))
        .collect();
    let mut out = page(inbox, &args);
    let count = out.messages.len() - usize::from(out.page.omitted_chars > 0);
    if !args.peek && count > 0 {
        req["advance_cursor"] = json!(!args.peek);
        req["limit"] = json!(count);
        expected.truncate(count);
        req["expected_page"] = json!(expected);
        let result = host.call(services::CHANNELS, "inbox", req).await?;
        out.remaining = result["remaining"].as_u64().unwrap_or_default() as usize;
    }
    Ok(out)
}
fn page(inbox: ChannelInboxRes, args: &ReadArgs) -> ReadMailboxRes {
    use crate::limits::{DEFAULT_MAX_BYTES, MAILBOX_DEFAULT_MAX_CHARS, truncate};
    let mut budget = nacho_sdk::output::ArrayBudget::new(if args.full {
        0
    } else {
        args.max_bytes.unwrap_or(DEFAULT_MAX_BYTES)
    });
    let mut messages = Vec::new();
    let mut omitted_chars = 0;

    for entry in inbox.entries {
        let m = entry.message;
        let mut mail = Message {
            agent: (!matches!(m.author_id.as_str(), "user" | "system")).then_some(AgentSource {
                session_id: m.author_id,
                title: m.author_label,
            }),
            message: m.body,
        };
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

    let truncated = omitted_chars > 0 || returned < inbox.remaining as usize;
    ReadMailboxRes {
        remaining: inbox.remaining as usize,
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
async fn notice(host: &impl Host, id: &str) -> Option<String> {
    let _ = command(host, id, "migrate").await;
    let res = host
        .call(
            services::CHANNELS,
            "inbox",
            json!({"session_id":id,"limit":1}),
        )
        .await
        .ok()?;
    let n = res["remaining"].as_u64()?;
    (n > 0).then(|| {
        format!("{n} unread channel messages. Use channels_inbox or read_mailbox for DMs.")
    })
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

pub(crate) async fn recover(host: &impl Host, id: &str) -> Result<bool, HostError> {
    if !wake_pending(host, id).await? {
        return Ok(false);
    }
    if !crate::runtime::session_waiting_approval(host, id).await {
        crate::tasks::on_session_done(host, id).await;
    }
    Ok(true)
}
