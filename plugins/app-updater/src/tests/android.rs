use super::*;
use crate::coordinator::{Mode, run};
use nacho_contracts::topics;

fn android() -> MockHost {
    MockHost::new(AppEnvironment {
        install_kind: InstallKind::AndroidApk,
        target: Some("android-aarch64".into()),
        ..appimage_env("1")
    })
}

async fn render(host: &MockHost) -> Value {
    api::dispatch(host, UI_SERVICE, "render_ui", json!({}))
        .await
        .unwrap()
}

#[tokio::test]
async fn android_permission_is_inline_and_install_never_restarts() {
    let host = android();
    host.set_update(Some(sample_update("1", "2")));
    let check = ui_action(&host, "check_updates", Value::Null).await;
    assert!(check.ok && check.message.is_none());
    let ui = render(&host).await.to_string();
    assert!(ui.contains("Android app · v1") && ui.contains("Install update"));
    assert!(!ui.contains("Advanced") && !ui.contains("Restart"));
    let payload = json!({"version":"2"});
    *host.install_error.lock().unwrap() = Some(HostError::new(
        "permission_required",
        "Allow installs from this source.",
    ));
    let denied = ui_action(&host, "install_update", payload.clone()).await;
    assert!(!denied.ok && denied.message.is_none());
    assert!(host.live.view().desktop_error.is_none());
    assert_eq!(
        host.live.view().desktop_notice.as_deref(),
        Some("Allow installs from this source.")
    );
    let ui = render(&host).await.to_string();
    assert!(
        ui.contains("Allow installs") && ui.contains("warning") && ui.contains("Install update")
    );
    host.respond(
        services::APP_UPDATE,
        "install_update",
        json!({"installed_version":"2","restarted":false,"message":"Update installed."}),
    );
    let prior_status_calls = calls(&host, "status");
    assert!(ui_action(&host, "install_update", payload).await.ok);
    assert!(host.live.view().desktop_notice.is_none());
    assert_eq!(calls(&host, "status"), prior_status_calls);
    assert_eq!(calls(&host, "install_update")[1]["restart"], false);
    assert_eq!(
        crate::state::load(&host).await.unwrap().history[0].label,
        "Android app"
    );
}

#[tokio::test]
async fn check_button_shares_row_with_success_and_error_feedback() {
    for host in [android(), MockHost::new(appimage_env("1"))] {
        let res = ui_action(&host, "check_updates", Value::Null).await;
        assert!(res.ok && res.message.is_none());
        let ui = render(&host).await;
        let row = &ui["root"]["children"][0]["children"][1]["children"];
        assert_eq!(row[0]["label"], "Check now");
        assert_eq!(row[1]["children"][0]["value"], "Up to date");
        assert_eq!(row[1]["children"][0]["tone"], "success");
        assert_eq!(row[1]["children"][1]["tone"], "muted");
        let st = crate::state::load(&host).await.unwrap();
        let err = HostError::new("offline", "Network unavailable.");
        assert!(
            api::apply_desktop_check(&host, &st, Err(err))
                .await
                .is_err()
        );
        let ui = render(&host).await;
        assert!(ui.to_string().contains("Network unavailable."));
        let status = &ui["root"]["children"][0]["children"][1]["children"][1]["children"][0];
        assert_eq!(status["tone"], "danger");
        assert_eq!(status["value"], "Check failed");
    }
}

#[tokio::test]
async fn automatic_checks_use_cache_but_manual_checks_bypass_it() {
    let host = android();
    run(&host, Mode::Startup).await.unwrap();
    run(&host, Mode::Automatic).await.unwrap();
    run(&host, Mode::Check).await.unwrap();
    let flags: Vec<_> = calls(&host, "check_update")
        .iter()
        .map(|req| req["background"].as_bool().unwrap())
        .collect();
    assert_eq!(flags, [true, true, false]);
}

#[tokio::test]
async fn installer_progress_only_updates_an_active_install() {
    let host = android();
    let guard = host.live.try_start().unwrap().unwrap();
    host.live.view().desktop_updating = true;
    let progress = json!({"app_update_progress":"Downloading 42%"});
    api::handle_event(&host, topics::UPDATES_CHANGED, progress.clone())
        .await
        .unwrap();
    let header = render(&host).await["root"]["children"][0].to_string();
    assert!(header.contains("Downloading 42%") && header.contains("spinner"));
    drop(guard);
    api::handle_event(&host, topics::UPDATES_CHANGED, progress)
        .await
        .unwrap();
    assert!(host.live.view().progress.is_none());
}

#[tokio::test]
async fn failed_checks_and_installs_do_not_duplicate_inline_errors() {
    let host = android();
    host.set_update(Some(sample_update("1", "2")));
    assert!(ui_action(&host, "check_updates", Value::Null).await.ok);
    *host.install_error.lock().unwrap() =
        Some(HostError::new("download", "APK verification failed."));
    let failed = ui_action(&host, "install_update", json!({"version":"2"})).await;
    assert!(!failed.ok && failed.message.is_none());
    assert_eq!(
        host.live.view().desktop_error.as_deref(),
        Some("APK verification failed.")
    );
    host.respond(
        services::KERNEL_CONTROL,
        "call_parallel",
        json!([{"Err":"  "},{"Ok":null}]),
    );
    let res = ui_action(&host, "check_updates", Value::Null).await;
    assert!(res.ok && res.message.is_none());
    assert_eq!(
        host.live.view().desktop_error.as_deref(),
        Some("Check failed. Try again.")
    );
}
