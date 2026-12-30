use crate::{actor::*, host::*, store::*};
use nacho_contracts::channels::*;
use serde_json::{Value, json};
async fn reserve(h: &impl Host, zone: &str) -> Result<String> {
    let key = format!("next:{zone}");
    for _ in 0..32 {
        let prev = get::<u64>(h, DELIVERY, &key).await?;
        let n = prev.unwrap_or_default() + 1;
        if cas(h, DELIVERY, &key, prev.map(Value::from), n).await? {
            return Ok(format!("{zone}:{n}"));
        }
    }
    Err(conflict())
}
async fn indexed_id(h: &impl Host, zone: &str, ns: &str, key: &str) -> Result<String> {
    if let Some(id) = get(h, ns, key).await? {
        return Ok(id);
    }
    let id = reserve(h, zone).await?;
    if cas(h, ns, key, None, &id).await? {
        return Ok(id);
    }
    get(h, ns, key).await?.ok_or_else(conflict)
}

pub async fn create(h: &impl Host, a: &Actor, r: ChannelCreateReq) -> Result<Channel> {
    if r.kind == ChannelKind::Direct
        || r.name.trim().is_empty()
        || r.kind == ChannelKind::Swarm && !a.swarm
    {
        return Err(denied());
    }
    let id = match (r.kind, &r.external_ref) {
        (ChannelKind::Swarm, Some(board)) => {
            let key = format!("swarm:{}:{board}", a.target);
            let id = indexed_id(h, &a.target, DELIVERY, &key).await?;
            if let Some(existing) = get::<Channel>(h, META, &id).await? {
                if existing.created_by != a.id {
                    return Err(denied());
                }
                return Ok(existing);
            }
            id
        }
        _ => reserve(h, &a.target).await?,
    };
    let c = Channel {
        id,
        zone_id: a.target.clone(),
        kind: r.kind,
        name: r.name,
        topic: r.topic,
        post_policy: r.post_policy,
        created_by: a.id.clone(),
        created_at_ms: h.now(),
        next_seq: 1,
        external_ref: r.external_ref,
        archived: false,
    };
    let swarm = c.kind == ChannelKind::Swarm;
    add(
        h,
        &c,
        &a.id,
        swarm.then(|| "coordinator".into()),
        ChannelRole::Owner,
    )
    .await?;
    if swarm {
        add(h, &c, "user", None, ChannelRole::Admin).await?;
    }
    if !cas(h, META, &c.id, None, &c).await? {
        return Err(conflict());
    }
    Ok(c)
}
pub async fn direct(h: &impl Host, a: &Actor, p: &str) -> Result<Channel> {
    let mut ids = [a.id.as_str(), p];
    ids.sort();
    let key = format!(
        "dm:{}:{}:{}",
        a.target,
        ids[0].replace('%', "%25").replace(':', "%3A"),
        ids[1].replace('%', "%25").replace(':', "%3A")
    );
    let id = indexed_id(h, &a.target, "channels_dm_index", &key).await?;
    if get::<Channel>(h, META, &id).await?.is_none() {
        let c = Channel {
            id: id.clone(),
            zone_id: a.target.clone(),
            kind: ChannelKind::Direct,
            name: ids.join(" · "),
            created_by: a.id.clone(),
            created_at_ms: h.now(),
            next_seq: 1,
            ..Default::default()
        };
        for id in ids {
            add(h, &c, id, None, ChannelRole::Member).await?;
        }
        cas(h, META, &c.id, None, &c).await?;
    }
    let c = channel(h, a, &id).await?;
    joined(h, &c, p).await?;
    Ok(c)
}
async fn reserve_handle(
    h: &impl Host,
    c: &Channel,
    principal: &str,
    handle: &str,
) -> Result<()> {
    let name = handle.to_lowercase();
    if matches!(name.as_str(), "" | "user" | "system" | "all")
        || name == "coordinator" && principal != c.created_by
    {
        return Err(HostError::new("invalid_handle", "Reserved channel handle"));
    }
    let taken = || HostError::new("handle_taken", "Channel handle already in use");
    if members(h, &c.id).await?.iter().any(|m| {
        m.principal_id != principal
            && m.handle.as_ref().is_some_and(|s| s.to_lowercase() == name)
    }) {
        return Err(taken());
    }
    let key = format!("handle:{}:{name}", c.id);
    if !cas(h, DELIVERY, &key, None, principal).await?
        && get::<String>(h, DELIVERY, &key).await?.as_deref() != Some(principal)
    {
        return Err(taken());
    }
    Ok(())
}

async fn add(
    h: &impl Host,
    c: &Channel,
    p: &str,
    handle: Option<String>,
    role: ChannelRole,
) -> Result<ChannelMember> {
    let handle = handle.map(|s| s.trim().to_owned());
    if let Some(name) = &handle {
        if let Some(existing) = member(h, &c.id, p).await?
            && (existing.state == MemberState::Banned
                || existing.handle.as_ref().is_some_and(|s| !s.eq_ignore_ascii_case(name)))
        {
            return Err(denied());
        }
        reserve_handle(h, c, p, name).await?;
    }
    edit(h, &c.id, p, |old| {
        if let Some(m) = old {
            if m.state == MemberState::Banned {
                return Err(missing());
            }
            return Ok(ChannelMember {
                state: MemberState::Joined,
                handle: m.handle.or_else(|| handle.clone()),
                ..m
            });
        }
        Ok(ChannelMember {
            channel_id: c.id.clone(),
            principal_id: p.into(),
            handle: handle.clone(),
            role,
            joined_at_ms: h.now(),
            last_read_seq: c.next_seq.saturating_sub(1),
            ..Default::default()
        })
    })
    .await
}
async fn leave(h: &impl Host, me: &ChannelMember) -> Result<Value> {
    if me.role == ChannelRole::Owner
        && !members(h, &me.channel_id).await?.iter().any(|m| {
            m.principal_id != me.principal_id
                && m.state == MemberState::Joined
                && m.role == ChannelRole::Owner
        })
    {
        return Err(HostError::new("last_owner", "Promote another owner before leaving"));
    }
    let member = edit(h, &me.channel_id, &me.principal_id, |old| {
        let mut member = old.filter(|m| m.role == me.role).ok_or_else(conflict)?;
        member.state = MemberState::Left;
        Ok(member)
    })
    .await?;
    encode(&member)
}

pub async fn update(h: &impl Host, a: &Actor, method: &str, v: Value) -> Result<Value> {
    let c = channel(h, a, text(&v, "channel_id")).await?;
    if method == "join" && c.kind == ChannelKind::Public {
        return encode(
            &add(
                h,
                &c,
                &a.id,
                decode(v["handle"].clone())?,
                ChannelRole::Member,
            )
            .await?,
        );
    }
    let me = joined(h, &c, &a.id).await?;
    if method == "manage" && v["action"] == "set_notify_mode" {
        let mode = decode(v["notify_mode"].clone())?;
        return encode(
            &edit(h, &c.id, &a.id, |old| {
                Ok(ChannelMember {
                    notify_mode: mode,
                    ..old.ok_or_else(missing)?
                })
            })
            .await?,
        );
    }
    if c.kind == ChannelKind::Direct {
        return Err(denied());
    }
    if method == "leave" {
        return leave(h, &me).await;
    }
    if !admin(me.role) && !(c.kind == ChannelKind::Swarm && a.swarm) {
        return Err(denied());
    }
    match method {
        "invite" => encode(
            &add(
                h,
                &c,
                text(&v, "principal_id"),
                decode(v["handle"].clone())?,
                ChannelRole::Member,
            )
            .await?,
        ),
        "manage" => manage(h, c, me.role, decode::<ChannelManageReq>(v)?.action).await,
        _ => Err(denied()),
    }
}
async fn manage(
    h: &impl Host,
    mut c: Channel,
    role: ChannelRole,
    action: ChannelManageAction,
) -> Result<Value> {
    use ChannelManageAction::*;
    let old = json!(c);
    match action {
        Rename { name } if !name.trim().is_empty() => c.name = name,
        SetTopic { topic } => c.topic = topic,
        SetArchived { archived } => c.archived = archived,
        SetPostPolicy { post_policy } => c.post_policy = post_policy,
        SetMemberRole {
            principal_id,
            role: new,
        } if role == ChannelRole::Owner => {
            return encode(
                &edit(h, &c.id, &principal_id, |old| {
                    let m = old
                        .filter(|m| m.state == MemberState::Joined && m.role != ChannelRole::Owner)
                        .ok_or_else(denied)?;
                    Ok(ChannelMember { role: new, ..m })
                })
                .await?,
            );
        }
        SetMemberState {
            principal_id,
            state,
        } => {
            return encode(
                &edit(h, &c.id, &principal_id, |old| {
                    let m = old.filter(|m| !admin(m.role)).ok_or_else(denied)?;
                    Ok(ChannelMember { state, ..m })
                })
                .await?,
            );
        }
        _ => return Err(denied()),
    }
    if !cas(h, META, &c.id, Some(old), &c).await? {
        return Err(conflict());
    }
    encode(&c)
}
