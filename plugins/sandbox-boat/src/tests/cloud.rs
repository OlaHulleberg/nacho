use super::device::Device;
use super::*;

fn mount(default: Option<&str>, key: Option<&'static str>) -> Device {
    Device::mount(
        crate::SandboxBoatNativePlugin::new(),
        services::SANDBOXES,
        default,
        key,
    )
}

#[test]
fn enrolled_device_shows_cloud_sizing_without_local_credentials_or_actions() {
    for default in ["remote", "local"] {
        let device = mount(Some(default), None);
        let provider = device.registered();
        assert_eq!(provider["readiness"], "ready");
        assert_eq!(provider["status_detail"], "Connected via Cloud · Cloud VM");
        assert_eq!(provider["instance_spec"], "Cloud VM");
        assert_eq!(provider["rate_card"]["vm_rate_multiplier"], 2.0);
        assert!(provider.get("config_fields").is_none());
        assert!(provider.get("actions").is_none());
        assert_eq!(
            device.invoke("probe_usage", Value::Null)["method"],
            "probe_usage"
        );
    }
}

#[test]
fn runtime_events_refresh_the_provider_without_registration_loops() {
    let device = mount(Some("local"), None);
    device.check_events("needs_auth");
    assert_eq!(device.registered()["config_fields"][0]["key"], "api_key");
}

#[test]
fn direct_calls_use_the_pool_and_only_forward_the_sizing_field_from_ui() {
    let device = mount(Some("remote"), None);
    for method in [
        "inventory",
        "lifecycle_gc",
        "status",
        "sleep",
        "changes",
        "release_workspace",
        "exec",
    ] {
        let input = json!({"session_id":"s"});
        assert_eq!(device.invoke(method, input.clone())["method"], method);
        let requests = device.requests();
        let payload = &requests.last().unwrap()["input"];
        assert_eq!(
            *payload,
            if method == "inventory" {
                Value::Null
            } else {
                input
            }
        );
    }
    for method in ["ui_action", "set_machine_type"] {
        let payload = json!({"machine_type":"large","other":"discard"});
        let input = if method == "ui_action" {
            json!({"action_id":"set_machine_type","payload":payload})
        } else {
            payload
        };
        assert_eq!(device.invoke(method, input)["method"], "set_machine_type");
    }
    let requests = device.requests();
    let sizes: Vec<_> = requests
        .iter()
        .filter(|r| r["method"] == "set_machine_type")
        .collect();
    assert_eq!(sizes.len(), 2);
    assert!(
        sizes
            .iter()
            .all(|r| r["input"] == json!({"machine_type":"large"}))
    );
}

#[test]
fn provider_uses_local_credentials_without_a_runtime_service_or_on_local() {
    assert_eq!(mount(None, None).registered()["readiness"], "needs_auth");
    for default in [None, Some("local")] {
        let device = mount(default, Some("fixture"));
        assert_eq!(device.registered()["readiness"], "ready");
        assert!(device.registered()["actions"].is_array());
        assert!(device.requests().is_empty());
    }
}
