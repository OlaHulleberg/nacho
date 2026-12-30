use crate::{actor::*, host::*, members, messages, store::*, tools, wake};
use nacho_contracts::{channels::*, topics};
use serde_json::{Value, json};

pub async fn mount(h: &impl Host) -> Result<()> {
    if !h.hub() {
        tools::register(h).await;
    }
    Ok(())
}

pub async fn dispatch(
    h: &impl Host,
    caller: Option<&str>,
    method: &str,
    input: Value,
) -> Result<Value> {
    if h.hub() {
        if caller.is_some() || method != "_apply" {
            return Err(denied());
        }
        return apply(
            h,
            &decode(input["actor"].clone())?,
            text(&input, "method"),
            input["input"].clone(),
        )
        .await;
    }
    if method == "invoke_tool" {
        if caller != Some("nacho.tools.core") {
            return Err(denied());
        }
        return tools::invoke(h, decode(input)?).await;
    }
    if caller == Some("nacho.tools.core") {
        return Err(denied());
    }
    if matches!(
        method,
        "claim" | "rearm" | "complete" | "pending" | "migrate"
    ) && caller != Some("nacho.orchestration")
    {
        return Err(denied());
    }
    execute(h, caller, method, input).await
}
pub async fn execute(
    h: &impl Host,
    caller: Option<&str>,
    method: &str,
    mut input: Value,
) -> Result<Value> {
    let a = resolve(h, caller, method, &input).await?;
    if method != "migrate" {
        return crate::scopes::route(h, a, method, input).await;
    }
    let key = format!("mailbox:{}", a.id);
    if get::<bool>(h, "channels_migrated", &key)
        .await?
        .unwrap_or_default()
    {
        return Ok(Value::Null);
    }
    let legacy = get(h, "orchestration_mailbox", &a.id)
        .await?
        .unwrap_or(Value::Null);
    let out = if legacy.is_null() {
        Value::Null
    } else {
        input["legacy"] = legacy;
        crate::scopes::route(h, a, method, input).await?
    };
    cas(h, "channels_migrated", &key, None, true).await?;
    Ok(out)
}
async fn apply(h: &impl Host, a: &Actor, method: &str, v: Value) -> Result<Value> {
    if !can_access_zone(&a.zone, &a.target) {
        return Err(missing());
    }
    let advance = v["advance_cursor"] == true;
    let changed = match method {
        "list" => return encode(&messages::summaries(h, a, decode(v)?).await?),
        "inbox" => encode(&messages::inbox(h, a, decode(v)?).await?)?,
        "read" => encode(&messages::read(h, a, decode(v)?).await?)?,
        "create" => encode(&members::create(h, a, decode(v)?).await?)?,
        "dm" => encode(&messages::dm(h, a, decode(v)?).await?)?,
        "post" => encode(&messages::post(h, a, decode(v)?).await?)?,
        "invite" | "join" | "leave" | "manage" => members::update(h, a, method, v).await?,
        "pending" | "claim" | "rearm" | "complete" => return wake::change(h, a, method).await,
        "import_swarm" if a.swarm => messages::import_swarm(h, a, &v).await?,
        "migrate" => messages::migrate(h, a, &v["legacy"]).await?,
        _ => return Err(HostError::new("unknown_method", method)),
    };
    if !matches!(method, "inbox" | "read") || advance && method == "inbox" {
        let _ = h
            .emit(topics::CHANNELS_UPDATED, json!({"zone_id":a.target}))
            .await;
    }
    Ok(changed)
}

pub async fn single(h: &impl Host, a: &Actor, method: &str, input: Value) -> Result<Value> {
    if h.proxy() {
        h.call(
            "channel_router",
            "forward",
            json!({"actor":a,"method":method,"input":input}),
        )
        .await
    } else {
        apply(h, a, method, input).await
    }
}
