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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_is_optional_and_separate_from_action_payload() {
        let client = json!({
            "os": "android",
            "form_factor": "mobile",
            "input": "touch",
            "viewport": "wide"
        });
        let mut params = json!({
            "surface_id": "surface",
            "plugin_id": "plugin",
            "service": "service.test",
            "action_id": "click",
            "payload": {"client_context": "business value"},
            "client_context": client
        });
        let expected = params.clone();
        params["unrelated"] = json!(true);
        assert_eq!(json!(action(params.clone()).unwrap()), expected);
        assert_eq!(
            snapshot(params.clone()),
            json!({ "client_context": client })
        );
        params["client_context"] = json!({"os": "Bad OS"});
        let input = json!(action(params).unwrap());
        assert!(input.get("client_context").is_none());
        assert_eq!(input["payload"], expected["payload"]);
    }

    #[test]
    fn missing_or_malformed_metadata_does_not_change_legacy_requests() {
        assert_eq!(snapshot(json!({})), Value::Null);
        let legacy = json!({"since_version": 7, "include_surfaces": false});
        assert_eq!(update(legacy.clone()), legacy);
        let mut params = legacy.clone();
        params["client_context"] = json!({"os": 42});
        assert_eq!(update(params.clone()), legacy);
        params["client_context"] = json!({"os": "test-1", "viewport": "compact"});
        let normalized = update(params);
        assert_eq!(normalized["client_context"]["form_factor"], "unknown");
        assert_eq!(normalized["client_context"]["input"], "unknown");
        assert_eq!(normalized["since_version"], 7);
    }
}
