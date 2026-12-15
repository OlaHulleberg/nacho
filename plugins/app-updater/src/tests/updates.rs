use super::*;
use crate::manifest::{AUTO_CHECK_TOPIC, UI_SHELL_SERVICE};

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
async fn unavailable_component_only_links_to_registered_setup() {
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
    for sections in [
        json!([{"id":"agents"}]),
        json!([{"id":"acp-agents"}]),
        json!([{"id":"custom","replaces":["hosts"]}]),
        json!([]),
    ] {
        host.respond(
            UI_SHELL_SERVICE,
            "list_extensions",
            json!({"settings_sections":sections}),
        );
        let root = render(&host, SETTINGS_SLOT).await;
        assert!(root.to_string().contains("Connect a host."));
        assert!(find(&root, "action_id", "managed_apply").is_none());
        let link = find(&root, "label", "Set up host");
        if sections.as_array().unwrap().is_empty() {
            assert!(link.is_none());
        } else {
            let link = link.unwrap();
            assert_eq!(link["service"], UI_SHELL_SERVICE);
            assert_eq!(link["action_id"], "set_view");
            assert_eq!(
                link["payload"],
                json!({"view":"settings", "tab":sections[0]["id"]})
            );
        }
    }
}

#[tokio::test]
async fn one_progress_surface_and_stable_notice_height() {
    let host = MockHost::new(appimage_env("0.1.0"));
    offer(&host, "0.1.1").await;
    let initial = render(&host, SIDEBAR_FOOTER_SLOT).await;
    host.live().view().progress = Some("Updating engine…".into());
    for slot in [SIDEBAR_FOOTER_SLOT, SIDEBAR_FOOTER_COMPACT_SLOT] {
        let root = render(&host, slot).await;
        assert_eq!(root["style"]["height"], initial["style"]["height"]);
        assert!(root.to_string().contains("spinner"));
        assert!(find(&root, "action_id", "install_update").is_none());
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
async fn managed_auto_switch_reflects_remote_policy_over_local_held_state() {
    let host = MockHost::new(appimage_env("0.1.0"));
    host.respond(
        services::KERNEL_CONTROL,
        "status",
        json!({"active_services":[PROVIDER]}),
    );
    let on_key = format!("component:{PROVIDER}:remote-on");
    let off_key = format!("component:{PROVIDER}:remote-off");
    crate::state::change(&host, |st| {
        st.held.insert(on_key.clone());
        st.held.remove(&off_key);
    })
    .await
    .unwrap();
    host.respond(
        PROVIDER,
        "list",
        json!([
            {
                "id":"remote-on","label":"Remote on","category":"Runtime","target":"Remote",
                "auto_update":true,"can_apply":true,"status":"current","message":"Updating via Workstation…",
                "remote_auto_update":true
            },
            {
                "id":"remote-off","label":"Remote off","category":"Runtime","target":"Remote",
                "auto_update":true,"can_apply":true,"status":"current","remote_auto_update":false
            }
        ]),
    );
    let root = render(&host, SETTINGS_SLOT).await;
    assert_eq!(
        find(&root, "id", &format!("app-updater-auto-{on_key}")).unwrap()["checked"],
        true
    );
    assert_eq!(
        find(&root, "id", &format!("app-updater-auto-{off_key}")).unwrap()["checked"],
        false
    );
    assert!(
        root.to_string()
            .contains("Updating via Workstation…")
    );
}

#[tokio::test]
async fn manual_actions_preserve_outcomes_and_legacy_failures() {
    let host = MockHost::new(appimage_env("0.1.0"));
    host.respond(
        services::KERNEL_CONTROL,
        "status",
        json!({"active_services":[PROVIDER]}),
    );
    let payload = json!({"provider":PROVIDER,"id":"item"});
    for (response, expected, ok) in [
        (json!({"ok":true}), "applied", true),
        (json!({"ok":false}), "failed", false),
        (json!({"ok":true,"outcome":"failed"}), "failed", false),
        (
            json!({"ok":true,"outcome":"deferred_busy"}),
            "deferred_busy",
            true,
        ),
    ] {
        host.respond(PROVIDER, "apply", response);
        let result = ui_action(&host, "managed_apply", payload.clone()).await;
        assert_eq!(result.ok, ok);
        assert_eq!(result.data["outcome"], expected);
        assert_eq!(
            host.calls
                .lock()
                .unwrap()
                .iter()
                .rev()
                .find(|(_, m, _)| m == "apply")
                .unwrap()
                .2["background"],
            false
        );
    }
}
