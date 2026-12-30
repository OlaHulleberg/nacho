use crate::{actor::*, host::*, mentions::*, store::*, wake};
use nacho_contracts::{channels::*, services, storage::LogReadRes};
use serde_json::{Value, json};
pub async fn summaries(h: &impl Host, a: &Actor, r: ChannelListReq) -> Result<ChannelListRes> {
    let mut channels = vec![];
    for c in list::<Channel>(h, META, &format!("{}:", a.target)).await? {
        if c.zone_id != a.target || r.kind.is_some_and(|k| k != c.kind) {
            continue;
        }
        let membership = member(h, &c.id, &a.id).await?;
        let active = membership
            .as_ref()
            .filter(|m| m.state == MemberState::Joined);
        if active.is_none()
            && (c.kind != ChannelKind::Public
                || membership
                    .as_ref()
                    .is_some_and(|m| m.state == MemberState::Banned))
        {
            continue;
        }
        let unread_count = if let Some(m) = active {
            unread(h, &c, m).await?
        } else {
            0
        };
        channels.push(ChannelSummary {
            channel: c,
            membership,
            unread_count,
        })
    }
    Ok(ChannelListRes { channels })
}
pub async fn unread(h: &impl Host, c: &Channel, m: &ChannelMember) -> Result<u64> {
    let mut count = c.next_seq.saturating_sub(1).saturating_sub(m.last_read_seq);
    let mut cursor = m.last_read_seq;
    while cursor < m.last_post_seq.unwrap_or_default() {
        let rows = page(h, &c.id, cursor, 500).await?;
        let Some(last) = rows.last() else { break };
        cursor = last.seq;
        count = count.saturating_sub(
            rows.iter()
                .filter(|msg| msg.author_id == m.principal_id)
                .count() as u64,
        );
    }
    Ok(count)
}
async fn incoming(h: &impl Host, m: &ChannelMember, limit: usize) -> Result<Vec<ChannelMessage>> {
    let mut out = vec![];
    let mut cursor = m.last_read_seq;
    while out.len() < limit {
        let rows = page(h, &m.channel_id, cursor, limit - out.len()).await?;
        let Some(last) = rows.last() else { break };
        cursor = last.seq;
        out.extend(
            rows.into_iter()
                .filter(|msg| msg.author_id != m.principal_id),
        );
    }
    Ok(out)
}
async fn page(h: &impl Host, id: &str, after: u64, limit: usize) -> Result<Vec<ChannelMessage>> {
    let r: LogReadRes = call_json(
        h,
        services::STORAGE,
        "log_read",
        &json!({"stream":format!("channel:{id}"),"after_seq":after,"limit":limit}),
    )
    .await?;
    r.entries.into_iter().map(|row| decode(row.data)).collect()
}
async fn advance(h: &impl Host, id: &str, p: &str, seq: u64) -> Result<()> {
    edit(h, id, p, |old| {
        let mut m = old.ok_or_else(missing)?;
        m.last_read_seq = m.last_read_seq.max(seq);
        Ok(m)
    })
    .await?;
    Ok(())
}
pub async fn read(h: &impl Host, a: &Actor, r: ChannelReadReq) -> Result<ChannelReadRes> {
    let c = channel(h, a, &r.channel_id).await?;
    joined(h, &c, &a.id).await?;
    let mut messages = page(h, &c.id, r.after_seq, r.limit.unwrap_or(50).clamp(1, 500)).await?;
    let mut budget = nacho_sdk::output::ArrayBudget::new(r.max_bytes.unwrap_or(0));
    let mut omitted_chars = 0;
    let mut truncated_strings = 0;
    let mut returned = 0;
    for msg in &mut messages {
        let omitted = r
            .max_chars
            .map_or(0, |cap| nacho_sdk::output::truncate(&mut msg.body, cap));
        if !budget.include(msg, returned == 0) {
            break;
        }
        omitted_chars += omitted;
        truncated_strings += usize::from(omitted > 0);
        returned += 1;
    }
    messages.truncate(returned);
    let last = messages.last().map_or(r.after_seq, |m| m.seq);
    if r.advance_cursor && !messages.is_empty() {
        advance(h, &c.id, &a.id, last).await?;
    }
    Ok(ChannelReadRes {
        bytes: budget.bytes,
        omitted_chars,
        truncated_strings,
        members: members(h, &c.id).await?,
        has_more: last.saturating_add(1) < c.next_seq,
        channel: c,
        messages,
    })
}
pub async fn inbox(h: &impl Host, a: &Actor, r: ChannelInboxReq) -> Result<ChannelInboxRes> {
    let mut entries = Vec::new();
    let mut remaining = 0;
    let limit = r.limit.unwrap_or(50).clamp(1, 500);
    for s in summaries(
        h,
        a,
        ChannelListReq {
            zone_id: None,
            kind: r.kind,
        },
    )
    .await?
    .channels
    {
        if s.unread_count == 0 {
            continue;
        }
        let m = s.membership.ok_or_else(missing)?;
        remaining += s.unread_count;
        let rows = incoming(h, &m, limit.min(s.unread_count as usize)).await?;
        entries.extend(rows.into_iter().map(|message| InboxEntry {
            kind: s.channel.kind,
            message,
        }));
    }
    entries.sort_by_key(|e| e.message.created_at_ms);
    entries.truncate(limit);
    if let Some(expected) = r.expected_page
        && expected
            != entries
                .iter()
                .map(|e| (e.message.channel_id.clone(), e.message.seq))
                .collect::<Vec<_>>()
    {
        return Err(conflict());
    }
    if r.advance_cursor {
        for e in &entries {
            advance(h, &e.message.channel_id, &a.id, e.message.seq).await?;
        }
        remaining = remaining.saturating_sub(entries.len() as u64);
    }
    Ok(ChannelInboxRes { entries, remaining })
}
fn check_size(body: &str) -> Result<()> {
    if body.len() > 1024 * 1024 {
        return Err(HostError::new("message_too_large", "Message exceeds 1 MiB"));
    }
    Ok(())
}

pub async fn dm(h: &impl Host, a: &Actor, r: ChannelDmReq) -> Result<ChannelPostRes> {
    check_size(&r.body)?;
    send_dm(h, a, r).await
}

async fn send_dm(h: &impl Host, a: &Actor, r: ChannelDmReq) -> Result<ChannelPostRes> {
    let target = r.principal_id.trim();
    if r.body.trim().is_empty() || target == a.id && a.caller != CallerKind::Orchestration {
        return Err(denied());
    }
    let sender = if target == a.id {
        Actor {
            id: "system".into(),
            label: Some("System".into()),
            all: false,
            swarm: false,
            ..a.clone()
        }
    } else {
        a.clone()
    };
    let c = crate::members::direct(h, &sender, target).await?;
    append(
        h,
        &sender,
        ChannelPostReq {
            channel_id: c.id,
            body: r.body,
            idempotency_key: r.idempotency_key,
            ..Default::default()
        },
        None,
    )
    .await
}
fn message(
    a: &Actor,
    c: &Channel,
    m: &ChannelMember,
    r: &ChannelPostReq,
    now: u64,
) -> Result<ChannelMessage> {
    if c.archived || r.body.trim().is_empty() {
        return Err(denied());
    }
    if !admin(m.role)
        && (c.post_policy == PostPolicy::AnnounceOnly
            || c.post_policy == PostPolicy::Restricted && m.role == ChannelRole::Guest)
    {
        return Err(denied());
    }
    let mut mentions = parse_mentions(&r.body);
    let mention_all = a.all
        && (admin(m.role) || c.kind == ChannelKind::Swarm)
        && mentions.iter().any(|s| s == "all");
    mentions.retain(|s| s != "all" || mention_all);
    Ok(ChannelMessage {
        seq: c.next_seq,
        channel_id: c.id.clone(),
        author_id: a.id.clone(),
        author_label: m.handle.clone().or_else(|| a.label.clone()),
        body: r.body.clone(),
        mentions,
        mention_all,
        idempotency_key: r.idempotency_key.clone(),
        reply_to_seq: r.reply_to_seq,
        created_at_ms: now,
    })
}
async fn duplicate(
    h: &impl Host,
    c: &Channel,
    msg: &ChannelMessage,
    key: &str,
) -> Result<Option<ChannelMessage>> {
    if let Some(m) = get::<ChannelMessage>(h, DELIVERY, key).await? {
        if m.author_id != msg.author_id {
            return Err(conflict());
        }
        return Ok(Some(m));
    }
    let mut cursor = 0;
    while cursor + 1 < c.next_seq {
        let rows = page(h, &c.id, cursor, 500).await?;
        cursor = rows.last().ok_or_else(conflict)?.seq;
        if let Some(old) = rows
            .into_iter()
            .find(|m| m.idempotency_key == msg.idempotency_key)
        {
            if old.author_id != msg.author_id {
                return Err(conflict());
            }
            return Ok(Some(old));
        }
    }
    Ok(None)
}
pub async fn post(h: &impl Host, a: &Actor, r: ChannelPostReq) -> Result<ChannelPostRes> {
    check_size(&r.body)?;
    append(h, a, r, None).await
}

async fn append(
    h: &impl Host,
    a: &Actor,
    r: ChannelPostReq,
    history: Option<&ChannelMessage>,
) -> Result<ChannelPostRes> {
    let id = &r.channel_id;
    for _ in 0..32 {
        let mut c = channel(h, a, id).await?;
        let me = joined(h, &c, &a.id).await?;
        let msg = match history {
            Some(row) => ChannelMessage {
                seq: c.next_seq,
                ..row.clone()
            },
            None => message(a, &c, &me, &r, h.now())?,
        };
        let key = r.idempotency_key.as_ref().map(|s| format!("idem:{id}:{s}"));
        if history.is_none_or(|row| row.seq != c.next_seq)
            && let Some(k) = &key
            && let Some(old) = duplicate(h, &c, &msg, k).await?
        {
            return Ok(ChannelPostRes {
                message: old,
                woken: vec![],
            });
        }
        let expected = encode(&c)?;
        c.next_seq += 1;
        let req = json!({"checkpoint":{"namespace":META,"key":id,"expected":expected,"value":c},"append":{"stream":format!("channel:{id}"),"data":msg}});
        let seq: u64 = call_json(h, services::STORAGE, "log_compare_append", &req).await?;
        if seq == 0 {
            continue;
        }
        if let Some(k) = key {
            cas(h, DELIVERY, &k, None, &msg).await?;
        }
        if history.is_some() {
            return Ok(ChannelPostRes {
                message: msg,
                woken: vec![],
            });
        }
        edit(h, id, &a.id, |old| {
            let mut m = old.ok_or_else(missing)?;
            m.last_post_seq = Some(m.last_post_seq.unwrap_or_default().max(seq));
            if m.last_read_seq + 1 == seq {
                m.last_read_seq = seq;
            }
            Ok(m)
        })
        .await?;
        let woken = wake::deliver(h, &c, &msg).await?;
        return Ok(ChannelPostRes {
            message: msg,
            woken,
        });
    }
    Err(conflict())
}
pub async fn import_swarm(h: &impl Host, a: &Actor, v: &Value) -> Result<Value> {
    let c = channel(h, a, text(v, "channel_id")).await?;
    if !a.swarm || c.kind != ChannelKind::Swarm || c.created_by != a.id {
        return Err(denied());
    }
    for row in decode::<Vec<ChannelMessage>>(v["messages"].clone())? {
        let request = ChannelPostReq {
            channel_id: c.id.clone(),
            idempotency_key: row.idempotency_key.clone(),
            ..Default::default()
        };
        if row.channel_id != c.id || request.idempotency_key.is_none() {
            return Err(denied());
        }
        append(h, a, request, Some(&row)).await?;
    }
    if let Some(roster) = v["roster"].as_array() {
        for row in roster {
            edit(h, &c.id, text(row, "session_id"), |old| {
                let mut member = old.ok_or_else(missing)?;
                let read = row["last_read_seq"].as_u64().unwrap_or_default();
                member.last_read_seq = member.last_read_seq.max(read);
                member.last_post_seq = member.last_post_seq.max(row["last_post_seq"].as_u64());
                if row["state"] == "killed" {
                    member.state = MemberState::Banned;
                }
                Ok(member)
            })
            .await?;
        }
    }
    Ok(Value::Null)
}

pub async fn migrate(h: &impl Host, a: &Actor, v: &Value) -> Result<Value> {
    if let Some(rows) = v["messages"].as_array() {
        for (i, row) in rows.iter().enumerate() {
            let body = text(row, "message");
            if body.is_empty() {
                continue;
            }
            let agent = &row["agent"];
            let sender = Actor {
                id: agent["session_id"]
                    .as_str()
                    .filter(|id| !id.is_empty() && *id != a.id)
                    .unwrap_or("user")
                    .into(),
                zone: a.zone.clone(),
                target: a.target.clone(),
                label: agent["title"].as_str().map(String::from),
                all: false,
                swarm: false,
                caller: CallerKind::Other,
            };
            send_dm(
                h,
                &sender,
                ChannelDmReq {
                    principal_id: a.id.clone(),
                    body: body.into(),
                    idempotency_key: Some(format!("legacy:{}:{i}", a.id)),
                },
            )
            .await?;
        }
    }
    Ok(Value::Null)
}
