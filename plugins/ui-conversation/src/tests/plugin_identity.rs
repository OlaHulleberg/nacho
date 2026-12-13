use super::*;

const BRIDGE: &str = "nacho.acp-remote";
const REMOTE_ICON: &str = "<svg><path id='relay'/></svg>";

fn plugin_host(provider: Value, repos: Value) -> FakeHost {
    let host = FakeHost {
        providers: Mutex::new(provider),
        kernel: Mutex::new(json!({
            "plugins": [{"id": BRIDGE, "version": "0.1.23", "state": "Active",
                         "provides": [services::ACP_REMOTE]}],
            "plugin_icons": {(BRIDGE): REMOTE_ICON}
        })),
        plugin_repos: Mutex::new(repos),
        ..Default::default()
    };
    host.seed_studio(json!({"active_view":"plugins"}));
    host
}

fn presets(service: &str, count: usize) -> Value {
    let mut state = provider_state(true);
    let mut preset = state["providers"][0].clone();
    preset["plugin_id"] = json!(BRIDGE);
    preset["service"] = json!(service);
    preset["label"] = json!("Harness label");
    preset["icon"] = json!("<svg><path id='harness'/></svg>");
    state["providers"] = Value::Array(
        (0..count)
            .map(|n| {
                preset["id"] = json!(format!("agent:{n}"));
                preset.clone()
            })
            .collect(),
    );
    state
}

#[test]
fn bridge_presets_never_brand_or_configure_their_owner() {
    let repos = json!({"catalog": [{"id": BRIDGE, "name": "ACP Remote", "version": "0.1.23"}]});
    for (service, count) in [
        (services::ACP_REMOTE, 1),
        (services::ACP_REMOTE, 4),
        ("service.provider.shared", 3),
    ] {
        let host = plugin_host(presets(service, count), repos.clone());
        for tab in ["all", "installed"] {
            assert!(action(&host, "set_plugin_tab", json!({"tab":tab})).ok);
            let page = render(&host);
            assert!(page.contains(REMOTE_ICON));
            assert!(!page.contains("harness'"));
            assert!(!page.contains("Harness label"));
            assert!(!page.contains("plugin-config-"));
        }
        assert!(action(&host, "browse_plugins", json!({"detail": BRIDGE})).ok);
        let page = render(&host);
        assert_eq!(page.matches(REMOTE_ICON).count(), 2);
        assert!(page.contains("v0.1.23 · Active"));
        assert!(!page.contains("Harness label"));
    }
}

#[test]
fn native_artwork_and_acronyms_survive_an_unavailable_repository() {
    let host = plugin_host(presets(services::ACP_REMOTE, 1), Value::Null);
    assert!(action(&host, "browse_plugins", json!({"detail": BRIDGE})).ok);
    let page = render(&host);
    assert!(page.contains("ACP Remote"));
    assert_eq!(page.matches(REMOTE_ICON).count(), 2);
}

#[test]
fn explicit_catalog_artwork_preserves_a_direct_provider_configuration_link() {
    let icon = "<svg><path id='catalog'/></svg>";
    let repos = json!({"catalog":[{"id":BRIDGE, "name":"Direct", "version":"1", "icon":icon}]});
    let host = plugin_host(presets("service.provider.direct", 1), repos);
    assert!(action(&host, "browse_plugins", json!({"detail": BRIDGE})).ok);
    let page = render(&host);
    assert_eq!(page.matches(icon).count(), 2);
    assert!(page.contains("plugin-config-"));
    assert!(page.contains("Harness label"));
}
