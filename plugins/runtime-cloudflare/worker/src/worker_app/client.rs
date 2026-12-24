use nacho_contracts::ui::{UiClientContext, UiClientRequest};
use nacho_kernel::{KernelError, Payload};
use serde::Serialize;

fn parse(raw: &str) -> Option<UiClientContext> {
    if raw.len() > 512 {
        return None;
    }
    let client: UiClientContext = serde_json::from_str(raw).ok()?;
    let valid = (1..=32).contains(&client.os.len())
        && client
            .os
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    valid.then_some(client)
}

fn wrap<T: Serialize>(raw: Option<&str>, request: T) -> Result<Payload, KernelError> {
    Payload::json(&UiClientRequest {
        request,
        client_context: raw.and_then(parse),
    })
}

#[cfg(target_arch = "wasm32")]
pub(super) fn input<T: Serialize>(
    req: &worker::Request,
    request: T,
) -> Result<Payload, KernelError> {
    let raw = req
        .headers()
        .get("x-nacho-ui-client")
        .map_err(super::worker_failure)?;
    wrap(raw.as_deref(), request)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nacho_contracts::ui::{UiActionReq, UiUpdateReq};
    use serde_json::{Value, json};

    #[test]
    fn context_is_validated_per_request_and_kept_out_of_action_data() {
        let raw = json!({"os":"android","form_factor":"mobile","input":"touch","viewport":"wide"});
        let payload = json!({"user_text":"hi"});
        let action: UiActionReq = serde_json::from_value(json!({
            "surface_id":"surface","plugin_id":"plugin","service":"service","action_id":"action",
            "payload":payload,"client_context":{"os":"spoofed"}
        }))
        .unwrap();
        let body: Value = wrap(Some(&raw.to_string()), &action)
            .unwrap()
            .parse_json()
            .unwrap();
        assert_eq!(body["client_context"], raw);
        assert_eq!(body["payload"], payload);
        let legacy: Value = wrap(None, &action).unwrap().parse_json().unwrap();
        assert!(legacy.get("client_context").is_none());
        let update: Value = wrap(Some(r#"{"os":"macos"}"#), UiUpdateReq::default())
            .unwrap()
            .parse_json()
            .unwrap();
        assert_eq!(update["client_context"]["os"], "macos");
        assert_eq!(update["client_context"]["viewport"], "unknown");
    }

    #[test]
    fn ignores_invalid_and_oversized_platform_headers() {
        for raw in [
            "{}",
            "garbage",
            r#"{"os":"ANDroid"}"#,
            r#"{"os":"a/b"}"#,
            r#"{"os":"a b"}"#,
        ] {
            assert!(parse(raw).is_none());
        }
        assert!(parse(&json!({"os":"x".repeat(33)}).to_string()).is_none());
        assert!(parse(&json!({"os":"android","extra":"x".repeat(512)}).to_string()).is_none());
    }
}
