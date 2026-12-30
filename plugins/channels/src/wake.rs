use crate::{actor::Actor, host::*, mentions::mention_targets_member, store::*};
use nacho_contracts::{channels::*, services};
use serde_json::{Value, json};
const MAX_WAKES: usize = 8;
const MAX_REWAKE_DEPTH: u64 = 4;
fn matches(m: &ChannelMember, c: &Channel, msg: &ChannelMessage) -> bool {
    if m.state != MemberState::Joined
        || m.notify_mode == NotifyMode::Muted
        || m.principal_id == msg.author_id
        || m.principal_id == "user"
        || m.principal_id.starts_with("ext:")
    {
        return false;
    }
    let handle = m.handle.as_ref().unwrap_or(&m.principal_id).to_lowercase();
    m.notify_mode == NotifyMode::All
        || c.kind == ChannelKind::Direct
        || msg
            .mentions
            .iter()
            .any(|name| mention_targets_member(name, &handle))
}
pub async fn deliver(h: &impl Host, c: &Channel, msg: &ChannelMessage) -> Result<Vec<String>> {
    let mut out = vec![];
    let parent = get::<Value>(h, DELIVERY, &format!("wake:{}", msg.author_id))
        .await?
        .unwrap_or_default();
    let depth = if parent["claimed"].is_number() {
        parent["depth"].as_u64().unwrap_or_default() + 1
    } else {
        0
    };
    if depth >= MAX_REWAKE_DEPTH {
        return Ok(out);
    }
    for m in members(h, &c.id)
        .await?
        .into_iter()
        .filter(|m| matches(m, c, msg))
        .take(MAX_WAKES)
    {
        let notice = ChannelNoticeSource {
            channel_id: c.id.clone(),
            kind: c.kind,
            title: c.name.clone(),
            unread_count: msg.seq.saturating_sub(m.last_read_seq),
            sender_id: Some(msg.author_id.clone()),
            sender_label: msg.author_label.clone(),
        };
        let key = format!("wake:{}", m.principal_id);
        save_pending(h, &key, &notice, depth).await?;
        let body = json!({"session_id":m.principal_id,"notice":notice,"zone_id":c.zone_id});
        let result = if h.hub() {
            h.call("channel_router", "wake", body).await
        } else {
            h.call(services::ORCHESTRATION, "_notify_channel_wake", body)
                .await
        };
        if result.is_ok() {
            out.push(m.handle.unwrap_or(m.principal_id));
        }
    }
    Ok(out)
}
async fn save_pending(
    h: &impl Host,
    key: &str,
    notice: &ChannelNoticeSource,
    depth: u64,
) -> Result<()> {
    for _ in 0..24 {
        let old = get::<Value>(h, DELIVERY, key).await?;
        let mut next = old.clone().unwrap_or(json!({}));
        next["pending"] = json!(notice);
        next["depth"] = json!(depth);
        if cas(h, DELIVERY, key, old, next).await? {
            return Ok(());
        }
    }
    Err(conflict())
}
pub async fn change(h: &impl Host, a: &Actor, op: &str) -> Result<Value> {
    let key = format!("wake:{}", a.id);
    for _ in 0..24 {
        let Some(old) = get::<Value>(h, DELIVERY, &key).await? else {
            return Ok(Value::Null);
        };
        let mut next = old.clone();
        let active = old["claimed"]
            .as_u64()
            .is_some_and(|t| h.now().saturating_sub(t) < 10000);
        if op == "pending" {
            return Ok(json!(
                old["pending"].is_object() || old["claimed"].is_number()
            ));
        }
        if op == "complete" {
            next["claimed"] = Value::Null;
            next["source"] = Value::Null;
        } else {
            if active && op == "claim" {
                return Ok(Value::Null);
            }
            if next["pending"].is_null() {
                next["pending"] = old["source"].clone();
            }
            next["claimed"] = Value::Null;
            if op == "claim" {
                let Some(id) = next["pending"]["channel_id"].as_str() else {
                    return Ok(Value::Null);
                };
                let c: Channel = get(h, META, id).await?.ok_or_else(missing)?;
                if !can_access_zone(&a.zone, &c.zone_id) {
                    return Err(missing());
                }
                if member(h, id, &a.id).await?.is_some_and(|m| {
                    m.state == MemberState::Joined && m.last_read_seq + 1 < c.next_seq
                }) {
                    next["source"] = next["pending"].clone();
                    next["claimed"] = json!(h.now());
                } else {
                    next["source"] = Value::Null;
                }
                next["pending"] = Value::Null;
            }
        }
        if cas(h, DELIVERY, &key, Some(old), &next).await? {
            return Ok(next["source"].clone());
        }
    }
    Err(conflict())
}
