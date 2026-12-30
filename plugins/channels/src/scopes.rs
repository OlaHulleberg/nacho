use crate::{actor::Actor, api::single, host::*, store::*};
use nacho_contracts::{channels::*, services, session::ROOT_ZONE_ID};
use serde_json::{Value, json};
use std::collections::BTreeMap;
pub async fn route(h: &impl Host, mut a: Actor, op: &str, input: Value) -> Result<Value> {
    if a.zone != ROOT_ZONE_ID {
        return single(h, &a, op, input).await;
    }
    let prefix = format!("scope:{}:", a.id.replace('%', "%25").replace(':', "%3A"));
    if a.target != a.zone && matches!(op, "dm" | "join" | "create") {
        let out = single(h, &a, op, input).await?;
        cas(
            h,
            DELIVERY,
            &format!("{prefix}{}", a.target),
            None,
            &a.target,
        )
        .await?;
        return Ok(out);
    }
    let aggregate = matches!(op, "inbox" | "list") && input["zone_id"].is_null();
    let wake = h.proxy() && matches!(op, "pending" | "claim" | "rearm" | "complete");
    if !aggregate && !wake {
        return single(h, &a, op, input).await;
    }
    let mut zones = vec![a.zone.clone()];
    zones.extend(list::<String>(h, DELIVERY, &prefix).await?);
    if zones.len() == 1 {
        return single(h, &a, op, input).await;
    }
    match op {
        "inbox" => inbox(h, &mut a, &zones, decode(input)?).await,
        "list" => {
            let mut result = ChannelListRes::default();
            for zone in zones {
                a.target = zone;
                let rows: ChannelListRes = decode(single(h, &a, op, input.clone()).await?)?;
                result.channels.extend(rows.channels);
            }
            encode(&result)
        }
        _ => wake_route(h, &mut a, zones, op, input).await,
    }
}
async fn wake_route(
    h: &impl Host,
    a: &mut Actor,
    zones: Vec<String>,
    op: &str,
    input: Value,
) -> Result<Value> {
    let key = format!("claim_zone:{}", a.id);
    if matches!(op, "complete" | "rearm") {
        a.target = get(h, DELIVERY, &key)
            .await?
            .unwrap_or_else(|| a.zone.clone());
        return single(h, a, op, input).await;
    }
    for zone in zones {
        a.target = zone;
        let result = single(h, a, op, input.clone()).await?;
        if op == "claim" && result.is_object() {
            call_void(
                h,
                services::STORAGE,
                "kv_put",
                &json!({"namespace":DELIVERY,"key":key,"value":a.target}),
            )
            .await?;
            return Ok(result);
        }
        if result == true {
            return Ok(result);
        }
    }
    Ok(Value::Null)
}
async fn inbox(
    h: &impl Host,
    a: &mut Actor,
    zones: &[String],
    r: ChannelInboxReq,
) -> Result<Value> {
    let mut all = ChannelInboxRes::default();
    let mut req = ChannelInboxReq {
        limit: r.limit,
        kind: r.kind,
        ..Default::default()
    };
    for z in zones {
        a.target.clone_from(z);
        let page: ChannelInboxRes = decode(single(h, a, "inbox", encode(&req)?).await?)?;
        all.entries.extend(page.entries);
        all.remaining += page.remaining;
    }
    all.entries.sort_by_key(|e| e.message.created_at_ms);
    all.entries.truncate(r.limit.unwrap_or(50).clamp(1, 500));
    if r.advance_cursor {
        let keys: Vec<_> = all
            .entries
            .iter()
            .map(|e| (e.message.channel_id.clone(), e.message.seq))
            .collect();
        if r.expected_page.is_some_and(|p| p != keys) {
            return Err(conflict());
        }
        let mut groups = BTreeMap::<String, Vec<_>>::new();
        for pair in keys {
            let (z, _) = pair.0.split_once(':').ok_or_else(missing)?;
            groups.entry(z.into()).or_default().push(pair);
        }
        for (z, keys) in groups {
            a.target = z;
            req.limit = Some(keys.len());
            req.expected_page = Some(keys);
            req.advance_cursor = true;
            single(h, a, "inbox", encode(&req)?).await?;
        }
        all.remaining = all.remaining.saturating_sub(all.entries.len() as u64);
    }
    encode(&all)
}
