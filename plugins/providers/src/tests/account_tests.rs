use nacho_contracts::providers::{DEFAULT_ACCOUNT_ID, ProviderStateRes, ResolveModelRes};
use serde_json::{Value, json};

use super::{FakeHost, dispatch, preset, register, save};

#[test]
fn non_default_account_stores_and_resolves_independently() {
    let host = FakeHost::default();
    register(&host, preset("alpha", true));
    save(&host, "alpha", Some("sk-default-1111"), None, None);
    let saved: ProviderStateRes = serde_json::from_value(dispatch(
        &host,
        "save_provider",
        json!({
            "provider_id": "alpha",
            "api_key": "sk-work-2222",
            "base_url": "https://work.example.com/v1",
            "account_id": "work"
        }),
    ))
    .expect("save work account");
    assert_eq!(saved.active_account_id.as_deref(), Some("work"));

    let active_resolved: ResolveModelRes =
        serde_json::from_value(dispatch(&host, "resolve_model", Value::Null)).expect("active");
    assert_eq!(active_resolved.config.effective_account_id(), "work");
    assert_eq!(active_resolved.config.account_id.as_deref(), Some("work"));
    assert_eq!(
        active_resolved.config.api_key.as_deref(),
        Some("sk-work-2222")
    );
    assert_eq!(
        active_resolved.config.base_url.as_deref(),
        Some("https://work.example.com/v1")
    );
    assert!(active_resolved.ready);

    let default_resolved: ResolveModelRes = serde_json::from_value(dispatch(
        &host,
        "resolve_model",
        json!({ "provider_id": "alpha", "account_id": "default" }),
    ))
    .expect("default");
    assert_eq!(
        default_resolved.config.effective_account_id(),
        DEFAULT_ACCOUNT_ID
    );
    assert!(default_resolved.config.account_id.is_none());
    assert_eq!(
        default_resolved.config.api_key.as_deref(),
        Some("sk-default-1111")
    );
    assert_eq!(
        default_resolved.config.base_url.as_deref(),
        Some(preset("alpha", true).default_base_url.as_str())
    );
}
