use nacho_contracts::protocol::RpcError;
use nacho_contracts::ui::{UiActionReq, UiClientContext, UiClientRequest};
use serde_json::{Value, json};

fn take_context(params: &mut Value) -> Option<UiClientContext> {
    let raw = params.as_object_mut()?.remove("client_context")?;
    if !raw.is_object() {
        return None;
    }
    let client: UiClientContext = serde_json::from_value(raw).ok()?;
    let valid = (1..=32).contains(&client.os.len())
        && client
            .os
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    valid.then_some(client)
}

pub(super) fn snapshot(mut params: Value) -> Value {
    match take_context(&mut params) {
        Some(client) => json!({ "client_context": client }),
        None => Value::Null,
    }
}

pub(super) fn update(mut params: Value) -> Value {
    if let Some(client) = take_context(&mut params) {
        params["client_context"] = json!(client);
    }
    params
}

pub(super) fn action(mut params: Value) -> Result<UiClientRequest<UiActionReq>, RpcError> {
    let client_context = take_context(&mut params);
    Ok(UiClientRequest {
        request: super::decode(params)?,
        client_context,
    })
}

