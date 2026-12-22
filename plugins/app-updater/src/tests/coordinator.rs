use super::*;

fn calls(host: &MockHost, method: &str) -> Vec<Value> {
    host.calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, m, _)| m == method)
        .map(|(_, _, v)| v.clone())
        .collect()
}

#[tokio::test]
async fn desktop_restart_fails_closed_then_accepts_idle_without_repositories() {
    let host = MockHost::new(appimage_env("1"));
    host.set_update(Some(sample_update("1", "2")));
    assert!(ui_action(&host, "check_updates", Value::Null).await.ok);
    let payload = json!({"version":"2"});
    assert!(!ui_action(&host, "install_update", payload.clone()).await.ok);
    host.respond(
        services::KERNEL_CONTROL,
        "status",
        json!({"active_work_count":2,"is_idle":false}),
    );
    let blocked = ui_action(&host, "install_update", payload.clone()).await;
    assert!(!blocked.ok && blocked.message.unwrap().contains("2 active turns"));
    assert!(calls(&host, "install_update").is_empty());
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
    assert!(ui_action(&host, "install_update", payload).await.ok);
    assert_eq!(calls(&host, "install_update").len(), 1);
}
