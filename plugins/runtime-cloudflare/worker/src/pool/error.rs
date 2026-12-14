use nacho_kernel::KernelError;
use serde_json::Value;

#[cfg(target_arch = "wasm32")]
pub(crate) fn sanitize(env: &worker::Env, message: &str) -> String {
    let secrets = ["NACHO_API_TOKEN", "NACHO_BOOTSTRAP_TOKEN", "BOAT_API_KEY"]
        .into_iter()
        .filter_map(|name| env.secret(name).ok().map(|value| value.to_string()));
    redact(message, secrets)
}

fn redact(message: &str, secrets: impl Iterator<Item = String>) -> String {
    let mut text = message.to_owned();
    for secret in secrets {
        if !secret.trim().is_empty() {
            text = text.replace(secret.trim(), "[redacted]");
        }
    }
    let lower = text.to_ascii_lowercase();
    let sensitive = [
        "bearer",
        "authorization",
        "x-api-key",
        "api_key",
        "api-key",
        "apikey",
        "api key",
        "token=",
        "token:",
        "token\"",
        "secret",
        "password",
        "nacp_",
        "ndev_",
        "sk-",
    ];
    if let Some(at) = sensitive
        .iter()
        .filter_map(|marker| lower.find(marker))
        .min()
    {
        text.truncate(at);
        text.push_str("[redacted]");
    }
    text.split_whitespace()
        .take(80)
        .map(|word| if word.len() > 48 { "[redacted]" } else { word })
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn response(error: &KernelError, sanitize: impl FnOnce(&str) -> String) -> Value {
    match error {
        KernelError::Plugin { code, message } if valid_code(code) => {
            let message = sanitize(message);
            serde_json::json!({
                "error":format!("plugin error [{code}]: {message}"),
                "code":code,
                "message":message
            })
        }
        other => serde_json::json!({"error":sanitize(&other.to_string())}),
    }
}

fn valid_code(code: &str) -> bool {
    !code.is_empty()
        && code.len() <= 64
        && code
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

pub(super) fn parse(body: &str, sanitize: impl FnOnce(&str) -> String) -> KernelError {
    let value = serde_json::from_str::<Value>(body).unwrap_or_default();
    let error = value["error"].as_str().unwrap_or_default();
    let (code, message) = value["code"]
        .as_str()
        .zip(value["message"].as_str())
        .or_else(|| error.strip_prefix("plugin error [")?.split_once("]: "))
        .unwrap_or((error, error));
    if !valid_code(code) {
        return KernelError::plugin("pool_unavailable", "Cloud pool operation failed");
    }
    KernelError::plugin(code, sanitize(message))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn structured_failure_keeps_the_ownership_code() {
        let error = KernelError::plugin("boat_ownership", "Ownership mismatch Bearer opaque");
        let body = response(&error, |s| redact(s, std::iter::empty())).to_string();
        assert!(!body.contains("opaque"));
        assert_eq!(
            parse(&body, str::to_owned).to_string(),
            "plugin error [boat_ownership]: Ownership mismatch [redacted]"
        );
    }

    #[test]
    fn preserves_plugin_failure_and_removes_credentials() {
        for detail in [
            "Bearer opaque",
            "ndev_opaque",
            "X-API-Key: opaque",
            "api_key=opaque",
            "fixture-key",
        ] {
            let message =
                format!("plugin error [sandbox_quota_exhausted]: Boat quota exceeded {detail}");
            let error = parse(&json!({"error":message}).to_string(), |s| {
                redact(s, ["fixture-key".to_owned()].into_iter())
            });
            assert_eq!(
                error.to_string(),
                "plugin error [sandbox_quota_exhausted]: Boat quota exceeded [redacted]"
            );
        }
        assert_eq!(
            parse(r#"{"error":"revision_conflict"}"#, str::to_owned).to_string(),
            "plugin error [revision_conflict]: revision_conflict"
        );
        assert!(
            !parse("unknown transport error: opaque", str::to_owned)
                .to_string()
                .contains("opaque")
        );
    }
}
