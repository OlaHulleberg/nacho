use super::*;
use crate::manifest::AUTO_CHECK_TOPIC;

const PROVIDER: &str = "service.update_provider.test";

async fn render(host: &MockHost, slot: &str) -> Value {
    let surface = api::dispatch(host, UI_SERVICE, "render_ui", json!({"slot":slot}))
        .await
        .unwrap();
    surface["root"].clone()
}

fn find<'a>(node: &'a Value, key: &str, value: &str) -> Option<&'a Value> {
    if node[key] == value {
        return Some(node);
    }
    node["children"]
        .as_array()?
        .iter()
        .find_map(|child| find(child, key, value))
}

async fn offer(host: &MockHost, version: &str) {
    host.set_update(Some(sample_update("0.1.0", version)));
    assert!(ui_action(host, "check_updates", Value::Null).await.ok);
}

#[tokio::test]
async fn version_and_restart_match_across_install_actions() {
    let host = MockHost::new(appimage_env("0.1.0"));
    offer(&host, "0.1.1").await;
    host.respond(
        services::KERNEL_CONTROL,
        "status",
        json!({"is_idle":true,"active_work_count":0}),
    );
    for slot in [
        SETTINGS_SLOT,
        SIDEBAR_FOOTER_SLOT,
        SIDEBAR_FOOTER_COMPACT_SLOT,
    ] {
        let root = render(&host, slot).await;
        let install = find(&root, "action_id", "install_update").unwrap();
        assert_eq!(install["payload"]["version"], "0.1.1");
        assert!(
            install["tooltip"]
                .as_str()
                .unwrap()
                .contains("Update & Restart")
        );
        if slot != SIDEBAR_FOOTER_COMPACT_SLOT {
            assert_eq!(install["label"], "Update & Restart");
        }
    }
    let failed = ui_action(&host, "install_update", json!({"version":"0.1.1"})).await;
    assert!(!failed.ok);
    assert!(
        host.calls
            .lock()
            .unwrap()
            .iter()
            .any(|(svc, method, req)| svc == services::APP_UPDATE
                && method == "install_update"
                && req["restart"] == true)
    );
    let settings = render(&host, SETTINGS_SLOT).await;
    assert!(find(&settings, "tone", "danger").is_some());
    assert!(find(&settings, "action_id", "install_update").is_some());
}

#[tokio::test]
async fn dismissal_survives_remount_without_targeting_the_next_patch() {
    let host = MockHost::new(appimage_env("0.1.0"));
    offer(&host, "0.1.1").await;
    let strip = render(&host, SIDEBAR_FOOTER_SLOT).await;
    let payload = &find(&strip, "action_id", "dismiss_banner").unwrap()["payload"];
    assert_eq!(payload["version"], "0.1.1");
    assert!(ui_action(&host, "dismiss_banner", payload.clone()).await.ok);
    api::unmount(&host).await.unwrap();
    api::mount(&host).await.unwrap();
    api::handle_event(&host, AUTO_CHECK_TOPIC, Value::Null)
        .await
        .unwrap();
    for slot in [SIDEBAR_FOOTER_SLOT, SIDEBAR_FOOTER_COMPACT_SLOT] {
        assert!(render(&host, slot).await.is_null());
    }
    assert!(
        find(
            &render(&host, SETTINGS_SLOT).await,
            "action_id",
            "install_update"
        )
        .is_some()
    );
    offer(&host, "0.1.2").await;
    ui_action(&host, "dismiss_banner", payload.clone()).await;
    assert!(!ui_action(&host, "install_update", payload.clone()).await.ok);
    assert!(
        !host
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|(_, method, _)| method == "install_update")
    );
    for slot in [SIDEBAR_FOOTER_SLOT, SIDEBAR_FOOTER_COMPACT_SLOT] {
        let root = render(&host, slot).await;
        assert_eq!(
            find(&root, "action_id", "install_update").unwrap()["payload"]["version"],
            "0.1.2"
        );
    }
}

#[tokio::test]
async fn standalone_shows_availability_without_an_install_action_and_overrides_start_closed() {
    let env = AppEnvironment {
        self_update_supported: false,
        install_kind: InstallKind::Standalone,
        ..appimage_env("0.1.0")
    };
    let host = MockHost::new(env);
    assert!(ui_action(&host, "check_updates", Value::Null).await.ok);
    assert!(
        render(&host, SETTINGS_SLOT)
            .await
            .to_string()
            .contains("Standalone")
    );
    offer(&host, "0.1.1").await;
    let root = render(&host, SETTINGS_SLOT).await;
    assert!(root.to_string().contains("v0.1.1 is available"));
    assert!(find(&root, "action_id", "install_update").is_none());
    assert!(render(&host, SIDEBAR_FOOTER_SLOT).await.is_null());
    let advanced = find(&root, "title", "Advanced").unwrap();
    assert_eq!(advanced["type"], "collapsible");
    assert_eq!(advanced["default_open"], false);
    for field in ["app_updater_feed_url", "app_updater_pubkey"] {
        assert!(find(advanced, "field_id", field).is_some());
    }
}

#[tokio::test]
async fn unavailable_component_setup_prompts_are_not_rendered() {
    let host = MockHost::new(appimage_env("0.1.0"));
    host.respond(
        services::KERNEL_CONTROL,
        "status",
        json!({"active_services":[PROVIDER]}),
    );
    host.respond(
        PROVIDER,
        "list",
        json!([{
            "id":"proxy","label":"Proxy","category":"Daemon","target":"Remote",
            "status":"unavailable","message":"Connect a host."
        }]),
    );
    let root = render(&host, SETTINGS_SLOT).await;
    let text = root.to_string();
    assert!(!text.contains("Managed components"));
    assert!(!text.contains("Connect a host."));
    assert!(find(&root, "action_id", "managed_apply").is_none());
    assert!(find(&root, "label", "Set up host").is_none());
}

#[tokio::test]
async fn managed_progress_never_appears_in_the_sidebar_footer() {
    let host = MockHost::new(appimage_env("0.1.0"));
    host.live().view().progress = Some("Updating engine…".into());
    for slot in [SIDEBAR_FOOTER_SLOT, SIDEBAR_FOOTER_COMPACT_SLOT] {
        assert!(render(&host, slot).await.is_null());
    }
    host.live().view().desktop_updating = true;
    for slot in [SIDEBAR_FOOTER_SLOT, SIDEBAR_FOOTER_COMPACT_SLOT] {
        let root = render(&host, slot).await;
        assert!(root.to_string().contains("spinner"));
    }
}

#[tokio::test]
async fn in_flight_checks_respect_dismissals_and_feed_changes() {
    let host = MockHost::new(appimage_env("0.1.0"));
    offer(&host, "0.1.1").await;
    let (check, dismiss) = tokio::join!(
        ui_action(&host, "check_updates", Value::Null),
        ui_action(&host, "dismiss_banner", json!({"version":"0.1.1"})),
    );
    assert!(check.ok && dismiss.ok);
    assert!(render(&host, SIDEBAR_FOOTER_SLOT).await.is_null());
    let feed = "https://updates.example.org/next.json";
    let (old_check, save) = tokio::join!(
        ui_action(&host, "check_updates", Value::Null),
        ui_action(&host, "save_config", json!({"app_updater_feed_url":feed})),
    );
    assert!(!old_check.ok && save.ok);
    let st = crate::state::load(&host).await.unwrap();
    assert_eq!(st.feed_url, feed);
    assert!(st.available.is_none());
}

#[tokio::test]
async fn managed_components_are_not_rendered_as_manual_update_controls() {
    let host = MockHost::new(appimage_env("0.1.0"));
    host.respond(
        services::KERNEL_CONTROL,
        "status",
        json!({"active_services":[PROVIDER]}),
    );
    host.respond(
        PROVIDER,
        "list",
        json!([
            {
                "id":"remote-on","label":"Remote on","category":"Runtime","target":"Remote",
                "auto_update":true,"can_apply":true,"status":"available","latest_version":"2",
                "message":"Updating via Workstation…", "remote_auto_update":true
            },
            {
                "id":"remote-off","label":"Remote off","category":"Runtime","target":"Remote",
                "auto_update":true,"can_apply":true,"status":"available","latest_version":"2",
                "remote_auto_update":false
            }
        ]),
    );
    let root = render(&host, SETTINGS_SLOT).await;
    let text = root.to_string();
    assert!(text.contains("Runtime & tools"));
    assert!(text.contains("Remote on"));
    assert!(text.contains("Updating via Workstation…"));
    assert!(text.contains("Remote off"));
    assert!(find(&root, "action_id", "managed_apply").is_none());
    assert!(find(&root, "action_id", "managed_check").is_none());
    assert!(!text.contains("app-updater-auto-component:"));
}

#[tokio::test]
async fn manual_component_update_action_is_not_exposed() {
    let host = MockHost::new(appimage_env("0.1.0"));
    let result = ui_action(
        &host,
        "managed_apply",
        json!({"provider":PROVIDER,"id":"item"}),
    )
    .await;
    assert!(!result.ok);
    assert!(result.message.unwrap().contains("unsupported"));
}

