use super::*;
use crate::manifest::QUEUE_TOPIC;

async fn drain(host: &MockHost) {
    api::handle_event(host, QUEUE_TOPIC, Value::Null)
        .await
        .unwrap();
}

async fn enqueue(host: &MockHost, action: &str, payload: Value) {
    let result = ui_action(host, action, payload).await;
    assert!(result.ok);
    assert_eq!(result.message.as_deref(), Some("Update queued."));
}

#[tokio::test]
async fn overlapping_plugins_queue_once_in_order_and_revalidate_after_failure() {
    let host = MockHost::new(appimage_env("1"));
    let busy = host.live().try_start().unwrap().unwrap();
    for id in ["one", "two", "one", "three"] {
        enqueue(&host, "update_plugin", json!({"id":id})).await;
    }
    drain(&host).await;
    assert!(calls(&host, "update_plugin").is_empty());
    assert_eq!(host.live().view().pending.len(), 3);
    assert_eq!(
        calls(&host, "schedule").last().unwrap()["topic"],
        QUEUE_TOPIC
    );
    drop(busy);
    host.respond(
        services::PLUGIN_REPOS,
        "update_inventory",
        json!({"catalog":[
            {"id":"one","status":"update_available","installed_version":"1"},
            {"id":"two","status":"installed","installed_version":"2"},
            {"id":"three","status":"update_available","installed_version":"1"}
        ]}),
    );
    drain(&host).await;
    assert!(host.live().view().failed.contains("plugin:one"));
    assert!(
        host.emitted
            .lock()
            .unwrap()
            .iter()
            .any(|(t, _)| t == QUEUE_TOPIC)
    );
    host.respond(services::PLUGIN_REPOS, "update_plugin", json!({}));
    drain(&host).await;
    drain(&host).await;
    drain(&host).await;
    assert_eq!(
        calls(&host, "update_plugin"),
        ["one", "three"].map(|id| json!({"plugin_id":id,"skip_reconcile":true}))
    );
    assert!(host.live().view().pending.is_empty());
    assert!(host.live().view().progress.is_none());
}

#[tokio::test]
async fn desktop_install_queued_during_check_revalidates_version_and_restart_guard() {
    let host = MockHost::new(appimage_env("1"));
    host.set_update(Some(sample_update("1", "2")));
    assert!(ui_action(&host, "check_updates", Value::Null).await.ok);
    host.set_update(Some(sample_update("1", "3")));
    let (check, ()) = tokio::join!(
        biased;
        ui_action(&host, "check_updates", Value::Null),
        enqueue(&host, "install_update", json!({"version":"2"}))
    );
    assert!(check.ok);
    assert!(
        host.emitted
            .lock()
            .unwrap()
            .iter()
            .any(|(t, _)| t == QUEUE_TOPIC)
    );
    host.respond(
        services::KERNEL_CONTROL,
        "status",
        json!({"active_work_count":0,"is_idle":true}),
    );
    drain(&host).await;
    assert!(calls(&host, "install_update").is_empty());
    let busy = host.live().try_start().unwrap().unwrap();
    enqueue(&host, "install_update", json!({"version":"3"})).await;
    assert!(host.live().view().desktop_queued("3"));
    drop(busy);
    host.respond(
        services::KERNEL_CONTROL,
        "status",
        json!({"active_work_count":1,"is_idle":false}),
    );
    drain(&host).await;
    assert!(calls(&host, "install_update").is_empty());
    assert!(!host.live().view().desktop_updating);
    assert!(
        host.live()
            .view()
            .queue_error
            .as_ref()
            .unwrap()
            .contains("1 active turn")
    );
}

#[tokio::test]
async fn queued_desktop_install_runs_once_when_idle() {
    let host = MockHost::new(appimage_env("1"));
    host.set_update(Some(sample_update("1", "2")));
    assert!(ui_action(&host, "check_updates", Value::Null).await.ok);
    host.respond(
        services::KERNEL_CONTROL,
        "status",
        json!({"active_work_count":0,"is_idle":true}),
    );
    host.respond(
        services::APP_UPDATE,
        "install_update",
        json!({"installed_version":"2","restarted":true,"message":"Done"}),
    );
    let busy = host.live().try_start().unwrap().unwrap();
    for _ in 0..2 {
        enqueue(&host, "install_update", json!({"version":"2"})).await;
    }
    let sidebar = api::dispatch(
        &host,
        UI_SERVICE,
        "render_ui",
        json!({"slot":crate::manifest::SIDEBAR_FOOTER_SLOT}),
    )
    .await
    .unwrap()
    .to_string();
    assert!(sidebar.contains("Desktop update queued") && !sidebar.contains("install_update"));
    assert!(calls(&host, "install_update").is_empty());
    drop(busy);
    drain(&host).await;
    drain(&host).await;
    assert_eq!(calls(&host, "install_update").len(), 1);
    assert!(crate::state::load(&host).await.unwrap().available.is_none());
}

#[tokio::test]
async fn background_reconciliations_keep_their_owners_and_do_not_displace_manual_checks() {
    let host = MockHost::new(appimage_env("1"));
    for owner in ["a", "b"] {
        let input = json!({"count":1,"owner":owner,"background":true});
        api::dispatch(&host, UI_SERVICE, "update_components", input)
            .await
            .unwrap();
    }
    enqueue(&host, "check_updates", Value::Null).await;
    assert_eq!(host.live().view().pending.len(), 3);
    for owner in ["a", "b"] {
        assert!(matches!(
            host.live().view().pending.front(),
            Some(crate::coordinator::Mode::Components(1, Some(id))) if id == owner
        ));
        drain(&host).await;
    }
    assert!(calls(&host, "check_update").is_empty());
    drain(&host).await;
    assert_eq!(calls(&host, "check_update").len(), 1);
}

#[tokio::test]
async fn queued_manual_component_actions_stay_foreground_and_show_as_queued() {
    let host = MockHost::new(appimage_env("1"));
    let service = "service.update_provider.example";
    host.respond(
        services::KERNEL_CONTROL,
        "status",
        json!({"active_services":[service]}),
    );
    host.respond(service, "apply", json!({"ok":true}));
    host.respond(
        service,
        "list",
        json!([
            {"id":"a","label":"A","target":"local","category":"Tool","status":"available","can_apply":true},
            {"id":"b","label":"B","target":"local","category":"Runtime","status":"failed","can_apply":true}
        ]),
    );
    let busy = host.live().try_start().unwrap().unwrap();
    for (id, action) in [("a", "apply_component"), ("b", "retry_runtime")] {
        enqueue(
            &host,
            action,
            json!({"key":format!("component:{service}:{id}")}),
        )
        .await;
    }
    let ui = api::dispatch(&host, UI_SERVICE, "render_ui", json!({}))
        .await
        .unwrap()
        .to_string();
    assert!(ui.contains("2 queued") && ui.contains("Queued"));
    assert!(!ui.contains("apply_component") && !ui.contains("retry_runtime"));
    assert!(calls(&host, "apply").is_empty());
    drop(busy);
    drain(&host).await;
    drain(&host).await;
    assert_eq!(
        calls(&host, "apply"),
        ["a", "b"].map(|id| json!({"id":id,"background":false}))
    );
}
