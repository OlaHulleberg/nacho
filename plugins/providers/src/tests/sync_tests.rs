#![allow(clippy::unwrap_used, clippy::expect_used)]

use nacho_contracts::providers::{KeySource, ProviderPreset, ProviderStateRes};
use serde_json::{Value, json};

use crate::host::HostError;
use crate::store::ProviderConfig;
use crate::sync;

use super::{FakeHost, dispatch, find, preset, register, save, state};

fn set_list_models(host: &FakeHost, provider_id: &str, reply: Result<Value, HostError>) {
    host.list_models_replies
        .lock()
        .unwrap()
        .insert(provider_id.to_owned(), reply);
}

fn list_models_calls(host: &FakeHost) -> Vec<String> {
    host.list_models_calls.lock().unwrap().clone()
}

fn clear_list_models_calls(host: &FakeHost) {
    host.list_models_calls.lock().unwrap().clear();
}

fn load_stored_cfg(host: &FakeHost, provider_id: &str) -> ProviderConfig {
    let raw = host
        .kv_get(json!({ "namespace": "providers", "key": format!("cfg:{provider_id}") }))
        .unwrap();
    serde_json::from_value(raw["value"].clone()).unwrap_or_default()
}

fn save_stored_cfg(host: &FakeHost, provider_id: &str, cfg: &ProviderConfig) {
    host.kv_put(json!({
        "namespace": "providers",
        "key": format!("cfg:{provider_id}"),
        "value": serde_json::to_value(cfg).unwrap()
    }))
    .unwrap();
}

fn plugin_preset(id: &str, requires_key: bool) -> ProviderPreset {
    let mut p = preset(id, requires_key);
    p.service = format!("service.test.{id}");
    if !requires_key {
        p.key_source = KeySource::NotRequired;
    }
    p
}

#[test]
fn sync_stale_models_refreshes_stale_and_skips_fresh_within_ttl() {
    let host = FakeHost::default();
    register(&host, plugin_preset("ttl-alpha", true));
    register(&host, plugin_preset("ttl-beta", true));
    set_list_models(&host, "ttl-alpha", Ok(json!({ "models": ["alpha-v1"] })));
    set_list_models(&host, "ttl-beta", Ok(json!({ "models": ["beta-v1"] })));
    save(&host, "ttl-alpha", Some("sk-alpha-1234"), None, None);
    save(&host, "ttl-beta", Some("sk-beta-1234"), None, None);

    let mut stale_cfg = load_stored_cfg(&host, "ttl-alpha");
    stale_cfg.models_synced = true;
    stale_cfg.models_synced_at_ms = sync::now_ms().saturating_sub(sync::MODEL_SYNC_TTL_MS + 1_000);
    save_stored_cfg(&host, "ttl-alpha", &stale_cfg);

    set_list_models(&host, "ttl-alpha", Ok(json!({ "models": ["alpha-v2"] })));
    set_list_models(&host, "ttl-beta", Ok(json!({ "models": ["beta-v2"] })));
    clear_list_models_calls(&host);
    host.emitted.lock().unwrap().clear();

    let res = dispatch(&host, "sync_stale_models", json!({}));
    assert_eq!(res["changed"], json!(true));
    assert_eq!(list_models_calls(&host), vec!["ttl-alpha"]);
    let after: ProviderStateRes = serde_json::from_value(res).unwrap();
    assert_eq!(find(&after, "ttl-alpha").models, vec!["alpha-v2"]);
    assert_eq!(find(&after, "ttl-beta").models, vec!["beta-v1"]);
    assert!(!host.emitted().is_empty());

    clear_list_models_calls(&host);
    host.emitted.lock().unwrap().clear();
    let second = dispatch(&host, "sync_stale_models", json!({}));
    assert_eq!(second["changed"], json!(false));
    assert!(list_models_calls(&host).is_empty());
    assert!(host.emitted().is_empty());
}

#[test]
fn sync_models_preserves_native_reasoning_options() {
    let host = FakeHost::default();
    register(&host, plugin_preset("native-alpha", true));
    set_list_models(
        &host,
        "native-alpha",
        Ok(json!({
            "models": ["native-model"],
            "reasoning_levels": { "native-model": [] },
            "reasoning_options": {
                "native-model": [{ "value": "turbo", "label": "Max Harness" }]
            }
        })),
    );
    save(&host, "native-alpha", Some("sk-alpha-1234"), None, None);
    let res = dispatch(&host, "sync_stale_models", json!({}));
    let after: ProviderStateRes = serde_json::from_value(res).unwrap();
    let options = &find(&after, "native-alpha").model_reasoning_options["native-model"];
    assert_eq!(options[0].value, "turbo");
    assert_eq!(options[0].label(), "Max Harness");
    let stored = load_stored_cfg(&host, "native-alpha");
    assert_eq!(
        stored.fetched_reasoning_options["native-model"][0].value,
        "turbo"
    );
}

#[test]
fn sync_stale_models_migrates_stale_active_model_and_handles_legacy_zero_timestamp() {
    let host = FakeHost::default();
    register(&host, plugin_preset("legacy-alpha", false));
    let legacy = ProviderConfig {
        fetched_models: vec!["old-model".to_owned()],
        models_synced: true,
        models_synced_at_ms: 0,
        connected: true,
        ..ProviderConfig::default()
    };
    save_stored_cfg(&host, "legacy-alpha", &legacy);
    let _ = dispatch(
        &host,
        "select_model",
        json!({ "provider_id": "legacy-alpha", "model": "old-model" }),
    );
    set_list_models(&host, "legacy-alpha", Ok(json!({ "models": ["new-model"] })));
    clear_list_models_calls(&host);

    let res = dispatch(&host, "sync_stale_models", json!({}));
    let after: ProviderStateRes = serde_json::from_value(res).unwrap();
    assert_eq!(after.active_model, "new-model");
    assert_eq!(find(&after, "legacy-alpha").models, vec!["new-model"]);
    assert!(load_stored_cfg(&host, "legacy-alpha").models_synced_at_ms > 0);
}

#[test]
fn sync_stale_models_continues_past_unreachable_and_backs_off_failures() {
    let host = FakeHost::default();
    register(&host, plugin_preset("backoff-broken", false));
    register(&host, plugin_preset("backoff-healthy", false));
    set_list_models(
        &host,
        "backoff-broken",
        Err(HostError::new("offline", "connection refused")),
    );
    set_list_models(
        &host,
        "backoff-healthy",
        Ok(json!({ "models": ["healthy-v2"] })),
    );

    let res = dispatch(&host, "sync_stale_models", json!({}));
    assert_eq!(res["changed"], json!(true));
    let after: ProviderStateRes = serde_json::from_value(res).unwrap();
    assert_eq!(find(&after, "backoff-healthy").models, vec!["healthy-v2"]);

    clear_list_models_calls(&host);
    let second = dispatch(&host, "sync_stale_models", json!({}));
    assert_eq!(second["changed"], json!(false));
    assert!(list_models_calls(&host).is_empty());

    set_list_models(
        &host,
        "backoff-broken",
        Ok(json!({ "models": ["broken-recovered"] })),
    );
    let forced: ProviderStateRes =
        serde_json::from_value(dispatch(&host, "refresh_models", json!({}))).unwrap();
    assert_eq!(
        find(&forced, "backoff-broken").models,
        vec!["broken-recovered"]
    );
}

#[test]
fn sync_stale_models_skips_in_flight_providers() {
    let host = FakeHost::default();
    register(&host, plugin_preset("busy-provider", false));
    set_list_models(
        &host,
        "busy-provider",
        Ok(json!({ "models": ["fresh-model"] })),
    );
    let _guard = sync::lock_in_flight_for_test("busy-provider");

    let res = dispatch(&host, "sync_stale_models", json!({}));
    assert_eq!(res["changed"], json!(false));
    assert!(list_models_calls(&host).is_empty());

    let forced: ProviderStateRes =
        serde_json::from_value(dispatch(&host, "refresh_models", json!({}))).unwrap();
    assert_eq!(find(&forced, "busy-provider").models, vec!["fresh-model"]);
    assert_eq!(list_models_calls(&host), vec!["busy-provider"]);
}

#[test]
fn refresh_models_without_provider_id_refreshes_all_connected_providers() {
    let host = FakeHost::default();
    register(&host, plugin_preset("all-alpha", true));
    register(&host, plugin_preset("all-beta", true));
    register(&host, plugin_preset("all-disconnected", true));
    set_list_models(&host, "all-alpha", Ok(json!({ "models": ["a-1"] })));
    set_list_models(&host, "all-beta", Ok(json!({ "models": ["b-1"] })));
    save(&host, "all-alpha", Some("sk-a-1234"), None, None);
    save(&host, "all-beta", Some("sk-b-1234"), None, None);

    set_list_models(&host, "all-alpha", Ok(json!({ "models": ["a-2"] })));
    set_list_models(&host, "all-beta", Ok(json!({ "models": ["b-2"] })));
    set_list_models(&host, "all-disconnected", Ok(json!({ "models": ["d-2"] })));
    clear_list_models_calls(&host);

    let refreshed: ProviderStateRes =
        serde_json::from_value(dispatch(&host, "refresh_models", json!({}))).unwrap();
    assert_eq!(find(&refreshed, "all-alpha").models, vec!["a-2"]);
    assert_eq!(find(&refreshed, "all-beta").models, vec!["b-2"]);
    assert!(find(&refreshed, "all-disconnected").models.is_empty());
    let calls = list_models_calls(&host);
    assert!(calls.contains(&"all-alpha".to_owned()));
    assert!(calls.contains(&"all-beta".to_owned()));
    assert!(!calls.contains(&"all-disconnected".to_owned()));
}

#[test]
fn refreshed_preset_replaces_stale_audio_for_the_same_model() {
    let host = FakeHost::default();
    let mut p = plugin_preset("native-voice", false);
    register(&host, p.clone());
    dispatch(&host, "select_model", json!({"provider_id": p.id, "model": "m-one"}));

    for supported in [true, false] {
        let cached = ProviderConfig {
            fetched_models: p.models.clone(),
            fetched_audio: [("m-one".to_owned(), !supported)].into(),
            models_synced: true,
            models_synced_at_ms: sync::now_ms(),
            ..ProviderConfig::default()
        };
        save_stored_cfg(&host, &p.id, &cached);
        p.model_audio.insert("m-one".to_owned(), supported);
        register(&host, p.clone());

        let view = state(&host);
        assert_eq!(view.active_supports_audio, Some(supported));
        assert_eq!(find(&view, &p.id).model_audio["m-one"], supported);
        let resolved = dispatch(&host, "resolve_model", Value::Null);
        assert_eq!(resolved["supports_audio"], supported);
    }
}

#[test]
fn register_provider_clears_models_synced_at_ms_when_clearing_fetched_models() {
    let host = FakeHost::default();
    let mut p = plugin_preset("reg-gamma", false);
    p.models = vec!["old-1".to_owned()];
    register(&host, p.clone());
    save_stored_cfg(
        &host,
        "reg-gamma",
        &ProviderConfig {
            fetched_models: vec!["old-1".to_owned()],
            models_synced: true,
            models_synced_at_ms: 999_999,
            connected: true,
            ..ProviderConfig::default()
        },
    );

    p.models = vec!["new-1".to_owned()];
    register(&host, p);
    let cfg = load_stored_cfg(&host, "reg-gamma");
    assert!(!cfg.models_synced);
    assert_eq!(cfg.models_synced_at_ms, 0);
    assert!(cfg.fetched_models.is_empty());
    assert_eq!(find(&state(&host), "reg-gamma").models, vec!["new-1"]);
}

#[test]
fn selection_does_not_start_a_second_fetch_for_unsynced_models() {
    let host = FakeHost::default();
    register(&host, plugin_preset("selection", false));
    set_list_models(&host, "selection", Ok(json!({"models": ["other"]})));
    let selected = dispatch(
        &host,
        "select_model",
        json!({"provider_id": "selection", "model": "chosen"}),
    );
    assert_eq!(selected["active_model"], "chosen");
    assert!(list_models_calls(&host).is_empty());
}

fn shared_service_preset(id: &str, service: &str) -> ProviderPreset {
    let mut p = preset(id, false);
    p.service = service.to_owned();
    p.protocol = format!("remote:{id}");
    p.default_base_url.clear();
    p.key_source = KeySource::NotRequired;
    p
}

fn set_list_models_batch(host: &FakeHost, service: &str, reply: Result<Value, HostError>) {
    host.list_models_batch_replies
        .lock()
        .unwrap()
        .insert(service.to_owned(), reply);
}

fn batch_calls(host: &FakeHost) -> Vec<(String, Value)> {
    host.list_models_batch_calls.lock().unwrap().clone()
}

#[test]
fn shared_service_providers_use_single_list_models_batch_call() {
    let host = FakeHost::default();
    let shared = "service.shared.runtime";
    register(&host, shared_service_preset("batch-alpha", shared));
    register(&host, shared_service_preset("batch-beta", shared));
    register(&host, shared_service_preset("batch-gamma", shared));
    register(&host, shared_service_preset("solo-delta", "service.solo.delta"));

    set_list_models_batch(
        &host,
        shared,
        Ok(json!({
            "items": [
                {
                    "provider_id": "batch-alpha",
                    "models": ["a-fast", "a-pro"],
                    "model_labels": { "a-fast": "Alpha Fast" },
                    "reasoning_levels": { "a-pro": ["low", "high"] },
                    "vision": { "a-pro": true },
                    "error": null
                },
                {
                    "provider_id": "batch-beta",
                    "models": ["b-main"],
                    "error": null
                },
                {
                    "provider_id": "batch-gamma",
                    "models": [],
                    "error": "harness offline"
                }
            ]
        })),
    );
    set_list_models(&host, "solo-delta", Ok(json!({ "models": ["d-only"] })));

    let refreshed: ProviderStateRes =
        serde_json::from_value(dispatch(&host, "refresh_models", json!({}))).unwrap();
    let batches = batch_calls(&host);
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].0, shared);
    assert_eq!(batches[0].1["force"], json!(true));
    assert_eq!(batches[0].1["items"].as_array().unwrap().len(), 3);
    assert_eq!(list_models_calls(&host), vec!["solo-delta"]);
    assert_eq!(find(&refreshed, "batch-alpha").models, vec!["a-fast", "a-pro"]);
    assert_eq!(
        find(&refreshed, "batch-alpha")
            .model_labels
            .get("a-fast")
            .map(String::as_str),
        Some("Alpha Fast")
    );
    assert_eq!(find(&refreshed, "batch-beta").models, vec!["b-main"]);
    assert_eq!(find(&refreshed, "solo-delta").models, vec!["d-only"]);
}

#[test]
fn list_models_batch_unknown_method_falls_back_to_per_provider_list_models() {
    let host = FakeHost::default();
    let shared = "service.legacy.shared";
    register(&host, shared_service_preset("fb-one", shared));
    register(&host, shared_service_preset("fb-two", shared));
    set_list_models(&host, "fb-one", Ok(json!({ "models": ["one-live"] })));
    set_list_models(&host, "fb-two", Ok(json!({ "models": ["two-live"] })));

    let refreshed: ProviderStateRes =
        serde_json::from_value(dispatch(&host, "refresh_models", json!({}))).unwrap();
    assert_eq!(batch_calls(&host).len(), 1);
    let singles = list_models_calls(&host);
    assert_eq!(singles.len(), 2);
    assert!(singles.contains(&"fb-one".to_owned()));
    assert!(singles.contains(&"fb-two".to_owned()));
    assert_eq!(find(&refreshed, "fb-one").models, vec!["one-live"]);
    assert_eq!(find(&refreshed, "fb-two").models, vec!["two-live"]);
}

#[test]
fn single_provider_on_service_calls_list_models_directly() {
    let host = FakeHost::default();
    register(&host, shared_service_preset("single-only", "service.only.one"));
    set_list_models(
        &host,
        "single-only",
        Ok(json!({ "models": ["single-live"] })),
    );

    let refreshed: ProviderStateRes =
        serde_json::from_value(dispatch(&host, "refresh_models", json!({}))).unwrap();
    assert!(batch_calls(&host).is_empty());
    assert_eq!(list_models_calls(&host), vec!["single-only"]);
    assert_eq!(find(&refreshed, "single-only").models, vec!["single-live"]);
}

#[test]
fn refresh_and_sync_defer_catalog_refresh_without_blocking() {
    let host = FakeHost::default();
    let shared = "service.defer.shared";
    register(&host, shared_service_preset("defer-a", shared));
    register(&host, shared_service_preset("defer-b", shared));
    set_list_models_batch(
        &host,
        shared,
        Ok(json!({
            "items": [
                { "provider_id": "defer-a", "models": ["da-1"] },
                { "provider_id": "defer-b", "models": ["db-1"] }
            ]
        })),
    );

    let sync_res = dispatch(&host, "sync_stale_models", json!({}));
    assert_eq!(sync_res["changed"], json!(true));
    assert_eq!(batch_calls(&host)[0].1["force"], json!(false));

    let _ = dispatch(&host, "refresh_models", json!({}));
    let catalog_calls = host.catalog_refresh_requests.lock().unwrap().clone();
    assert_eq!(catalog_calls.len(), 2);
    assert_eq!(catalog_calls[0]["defer"], json!(true));
    assert_eq!(catalog_calls[0]["force"], json!(false));
    assert_eq!(catalog_calls[1]["defer"], json!(true));
    assert_eq!(catalog_calls[1]["force"], json!(true));
}
