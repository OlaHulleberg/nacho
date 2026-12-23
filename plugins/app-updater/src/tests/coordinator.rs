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

#[test]
fn runtime_row_identifies_builds_even_when_the_version_is_unchanged() {
    use nacho_contracts::managed_updates::{ManagedUpdate, UpdateStatus};
    let mut entry = crate::managed::Entry {
        service: "service.update_provider.example".into(),
        item: ManagedUpdate {
            label: "Example Runtime".into(),
            category: "Runtime".into(),
            current_version: Some("API 6".into()),
            latest_version: Some("API 6".into()),
            current_build_id: Some("build-41".into()),
            latest_build_id: Some("build-42".into()),
            target: "latest".into(),
            status: UpdateStatus::Updating,
            ..Default::default()
        },
    };
    let render = |entry: &crate::managed::Entry| {
        let node = crate::ui::render_settings_page(crate::ui::Page {
            st: &Default::default(),
            guard: None,
            live: &Default::default(),
            catalog: &Default::default(),
            components: std::slice::from_ref(entry),
        });
        serde_json::to_string(&node).unwrap()
    };
    let updating = render(&entry);
    assert!(updating.contains("build-41  →  build-42"));
    entry.item.message = Some("Waiting for another device".into());
    assert!(render(&entry).contains("Waiting for another device"));
    entry.item.message = None;
    entry.item.status = UpdateStatus::Current;
    entry.item.current_build_id = Some("build-42".into());
    let current = render(&entry);
    assert!(current.contains("Example Runtime") && current.contains("build-42"));
    assert!(!current.contains("build-41"));
    entry.item.current_build_id = Some(format!("r-42-{}", "a".repeat(40)));
    entry
        .item
        .latest_build_id
        .clone_from(&entry.item.current_build_id);
    assert!(render(&entry).contains("r-42-aaaaaaa\""));
    entry.item.status = UpdateStatus::Failed;
    entry.item.can_apply = true;
    assert!(render(&entry).contains("retry_runtime"));
}

#[test]
fn manual_check_can_probe_updating_runtimes_without_making_them_auto_eligible() {
    use nacho_contracts::managed_updates::{ManagedUpdate, UpdateStatus};
    let entries = ["Runtime", "Tools"].map(|category| crate::managed::Entry {
        service: "service.update_provider.example".into(),
        item: ManagedUpdate {
            id: category.into(),
            category: category.into(),
            auto_update: true,
            status: UpdateStatus::Updating,
            ..Default::default()
        },
    });
    let groups = crate::managed::check_groups(&entries);
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].1.len(), 1);
    assert_eq!(groups[0].1[0].item.id, "Runtime");
    assert!(!entries.iter().any(crate::managed::Entry::eligible));
}

#[tokio::test]
async fn retry_only_applies_a_still_failed_runtime_and_is_not_background_work() {
    use nacho_contracts::managed_updates::{ManagedUpdate, UpdateStatus};
    let host = MockHost::new(appimage_env("1"));
    let service = "service.update_provider.example";
    host.respond(
        services::KERNEL_CONTROL,
        "status",
        json!({"active_services":[service]}),
    );
    host.respond(service, "apply", json!({"ok":true,"outcome":"applied"}));
    let payload = json!({"key":format!("component:{service}:runtime")});
    let mut item = ManagedUpdate {
        id: "runtime".into(),
        category: "Runtime".into(),
        status: UpdateStatus::Failed,
        can_apply: true,
        ..Default::default()
    };
    host.respond(service, "list", json!([item]));
    assert!(ui_action(&host, "retry_runtime", payload.clone()).await.ok);
    item.status = UpdateStatus::Updating;
    host.respond(service, "list", json!([item]));
    assert!(!ui_action(&host, "retry_runtime", payload.clone()).await.ok);
    item.status = UpdateStatus::Failed;
    item.can_apply = false;
    host.respond(service, "list", json!([item]));
    assert!(!ui_action(&host, "retry_runtime", payload).await.ok);
    assert_eq!(
        calls(&host, "apply"),
        [json!({"id":"runtime","background":false})]
    );
}
