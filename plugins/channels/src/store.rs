use crate::host::*;
use nacho_contracts::{channels::*, services, storage::*};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
pub type Result<T> = std::result::Result<T, HostError>;
pub const META: &str = "channels_meta";
pub const MEMBERS: &str = "channels_members";
pub const DELIVERY: &str = "channels_delivery";
pub fn missing() -> HostError {
    HostError::new("channel_not_found", "Channel not found")
}
pub fn denied() -> HostError {
    HostError::new("forbidden", "Operation not allowed")
}
pub fn conflict() -> HostError {
    HostError::new("conflict", "Channel changed; retry")
}
pub async fn get<T: DeserializeOwned>(h: &impl Host, ns: &str, key: &str) -> Result<Option<T>> {
    let res: KvGetRes = call_json(
        h,
        services::STORAGE,
        "kv_get",
        &json!({"namespace":ns,"key":key}),
    )
    .await?;
    res.value.map(decode).transpose()
}
pub async fn list<T: DeserializeOwned>(h: &impl Host, ns: &str, prefix: &str) -> Result<Vec<T>> {
    let res: KvListRes = call_json(
        h,
        services::STORAGE,
        "kv_list",
        &json!({"namespace":ns,"prefix":prefix}),
    )
    .await?;
    res.entries.into_iter().map(|e| decode(e.value)).collect()
}
pub async fn cas(
    h: &impl Host,
    ns: &str,
    key: &str,
    old: Option<Value>,
    new: impl Serialize,
) -> Result<bool> {
    call_json(
        h,
        services::STORAGE,
        "kv_compare_put",
        &json!({"namespace":ns,"key":key,"expected":old,"value":new}),
    )
    .await
}
pub async fn member(h: &impl Host, id: &str, p: &str) -> Result<Option<ChannelMember>> {
    get(h, MEMBERS, &format!("{id}:{p}")).await
}
pub async fn members(h: &impl Host, id: &str) -> Result<Vec<ChannelMember>> {
    list(h, MEMBERS, &format!("{id}:")).await
}
pub async fn edit(
    h: &impl Host,
    id: &str,
    p: &str,
    f: impl Fn(Option<ChannelMember>) -> Result<ChannelMember>,
) -> Result<ChannelMember> {
    let key = format!("{id}:{p}");
    for _ in 0..24 {
        let old = get::<Value>(h, MEMBERS, &key).await?;
        let m = f(old.clone().map(decode).transpose()?)?;
        if old.as_ref() == Some(&encode(&m)?) {
            return Ok(m);
        }
        if cas(h, MEMBERS, &key, old, &m).await? {
            call_void(h,services::STORAGE,"kv_put",&json!({"namespace":"channels_member_index","key":format!("{p}:{id}"),"value":m.state==MemberState::Joined})).await?;
            return Ok(m);
        }
    }
    Err(conflict())
}
pub fn admin(role: ChannelRole) -> bool {
    matches!(
        role,
        ChannelRole::Owner | ChannelRole::Admin | ChannelRole::Moderator
    )
}
pub async fn channel(h: &impl Host, a: &crate::actor::Actor, id: &str) -> Result<Channel> {
    let c: Channel = get(h, META, id).await?.ok_or_else(missing)?;
    if c.zone_id != a.target || !can_access_zone(&a.zone, &c.zone_id) {
        return Err(missing());
    }
    Ok(c)
}
pub async fn joined(h: &impl Host, c: &Channel, p: &str) -> Result<ChannelMember> {
    member(h, &c.id, p)
        .await?
        .filter(|m| m.state == MemberState::Joined)
        .ok_or_else(missing)
}
