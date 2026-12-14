use super::device::Device;
use super::*;

fn mount(default: Option<&str>, key: Option<&'static str>) -> Device {
    Device::mount(
        crate::AcpHostBoatNativePlugin::new(),
        services::ACP_REMOTE,
        default,
        key,
    )
}

#[test]
fn enrolled_device_registers_and_refreshes_the_cloud_host() {
    for default in ["remote", "local"] {
        let device = mount(Some(default), None);
        let host = device.registered();
        assert_eq!(host["readiness"], "ready");
        assert_eq!(host["status_detail"], "Ready · Managed by Cloud");
        assert_eq!(device.invoke("refresh", Value::Null)["method"], "refresh");
        assert_eq!(device.registered(), host);
        assert_eq!(device.invoke("peek_endpoint", Value::Null), Value::Null);
        assert!(
            !device
                .requests()
                .iter()
                .any(|r| r["method"] == "peek_endpoint")
        );
    }
}

#[test]
fn runtime_events_refresh_the_host_without_registration_loops() {
    mount(Some("local"), None).check_events("needs_setup");
}

#[test]
fn host_uses_local_credentials_without_a_runtime_service_or_on_local() {
    assert_eq!(mount(None, None).registered()["readiness"], "needs_setup");
    for default in [None, Some("local")] {
        let device = mount(default, Some("fixture"));
        assert_eq!(device.registered()["readiness"], "ready");
        device.invoke("refresh", Value::Null);
        assert!(device.requests().is_empty());
    }
}
