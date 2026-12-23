#![allow(clippy::unwrap_used, clippy::expect_used)]

use nacho_contracts::providers::{KeySource, ProviderPreset};
use serde_json::{Value, json};

use crate::store::ProviderConfig;
use crate::sync;

use super::{FakeHost, dispatch, find, preset, register, state};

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
