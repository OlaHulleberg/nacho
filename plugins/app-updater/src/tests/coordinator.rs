use super::*;
use crate::manifest::{AUTO_CHECK_TOPIC, PERIODIC_TOPIC, RETRY_TOPIC};
use crate::state;
const PROVIDER: &str = "service.update_provider.demo";

fn setup() -> MockHost {
    let host = MockHost::new(AppEnvironment {
        self_update_supported: false,
        ..appimage_env("1")
    });
    host.respond(
        services::KERNEL_CONTROL,
        "status",
        json!({"active_services":[PROVIDER]}),
    );
    host.respond(PROVIDER,"list",json!([
        {"id":"engine","label":"Engine","category":"Runtime","target":"Local","auto_update":true,"can_apply":true,"status":"available","latest_version":"2"},
        {"id":"held","label":"Held","category":"CLI","target":"Local","auto_update":true,"can_apply":true,"status":"available"},
        {"id":"custom","label":"Custom","category":"CLI","target":"Local","auto_update":false,"can_apply":true,"status":"available"}
    ]));
    host.respond(PROVIDER, "check", json!({"ok":true}));
    host.respond(PROVIDER, "apply", json!({"ok":true}));
    host.respond(services::PLUGIN_REPOS, "refresh_inventory", inventory());
    host.respond(services::PLUGIN_REPOS, "update_inventory", inventory());
    host.respond(
        services::PLUGIN_REPOS,
        "apply_updates",
        json!({"updated":{"one":"2"}}),
    );
    host
}

fn inventory() -> Value {
    json!({"catalog":[
        {"id":"one","name":"One","status":"update_available","version":"2","installed_version":"1"},
        {"id":"two","name":"Two","status":"update_available","version":"2","installed_version":"1"}
    ]})
}

async fn event(host: &MockHost, topic: &str) {
    api::handle_event(host, topic, Value::Null).await.unwrap();
}

fn calls(host: &MockHost, method: &str) -> Vec<Value> {
    host.calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, m, _)| m == method)
        .map(|(_, _, v)| v.clone())
        .collect()
}

async fn pin(host: &MockHost) {
    for key in ["plugin:two", "component:service.update_provider.demo:held"] {
        assert!(
            ui_action(host, "set_auto_update", json!({"key":key,"checked":false}))
                .await
                .ok
        );
    }
}

#[tokio::test]
async fn migrates_explicit_false_once_and_never_applies_while_off() {
    for (ns, key, value) in [
        ("plugin_repos", "settings", json!({"auto_update":false})),
        ("app_updater", "state", json!({"auto_check":false})),
        ("app_updater", "state", json!({"auto_update":false})),
    ] {
        let host = setup();
        host.respond(ns, key, value);
        api::mount(&host).await.unwrap();
        assert!(!state::load(&host).await.unwrap().auto_update);
        event(&host, AUTO_CHECK_TOPIC).await;
        assert!(ui_action(&host, "check_updates", Value::Null).await.ok);
        assert!(calls(&host, "apply").is_empty() && calls(&host, "apply_updates").is_empty());
        assert!(
            ui_action(&host, "set_auto_update", json!({"checked":true}))
                .await
                .ok
        );
        api::mount(&host).await.unwrap();
        assert!(state::load(&host).await.unwrap().auto_update);
    }
}

#[tokio::test]
async fn default_on_scheduling_pins_and_dismissible_summary_without_self_update() {
    let host = setup();
    api::mount(&host).await.unwrap();
    let timers = calls(&host, "schedule");
    assert_eq!(timers[0]["delay_ms"], 5000);
    assert!((21_600_000..=21_900_000).contains(&timers[1]["delay_ms"].as_u64().unwrap()));
    assert!(state::load(&host).await.unwrap().auto_update);
    pin(&host).await;
    event(&host, PERIODIC_TOPIC).await;
    assert_eq!(calls(&host, "schedule").len(), 3);
    assert_eq!(
        calls(&host, "apply"),
        [json!({"id":"engine","background":true})]
    );
    assert_eq!(calls(&host, "apply_updates"), [json!({"ids":["one"]})]);
    assert!(calls(&host, "check_update").is_empty());
    let state = state::load(&host).await.unwrap();
    assert_eq!((state.installed, state.history.len()), (2, 2));
    assert!(state.last_checked.is_some());
    let strip = api::dispatch(
        &host,
        UI_SERVICE,
        "render_ui",
        json!({"slot":SIDEBAR_FOOTER_SLOT}),
    )
    .await
    .unwrap();
    assert!(
        strip
            .to_string()
            .contains("2 updates installed in the background")
    );
    assert!(
        ui_action(&host, "dismiss_update_notice", Value::Null)
            .await
            .ok
    );
    assert_eq!(state::load(&host).await.unwrap().installed, 0);
}

#[tokio::test]
async fn deferrals_are_coalesced_and_retry_only_the_affected_items() {
    let host = setup();
    pin(&host).await;
    host.respond(
        PROVIDER,
        "apply",
        json!({"ok":true,"outcome":"deferred_busy"}),
    );
    host.respond(
        services::PLUGIN_REPOS,
        "apply_updates",
        json!({"deferred":true}),
    );
    event(&host, AUTO_CHECK_TOPIC).await;
    assert_eq!(host.live().view().deferred.len(), 2);
    assert!(state::load(&host).await.unwrap().history.is_empty());
    event(&host, topics::AGENT_DONE).await;
    event(&host, topics::AGENT_DONE).await;
    assert_eq!(calls(&host, "schedule").len(), 1);
    assert_eq!(calls(&host, "schedule")[0]["topic"], RETRY_TOPIC);
    host.respond(PROVIDER, "apply", json!({"ok":true}));
    host.respond(
        services::PLUGIN_REPOS,
        "apply_updates",
        json!({"updated":{"one":"2"}}),
    );
    event(&host, RETRY_TOPIC).await;
    event(&host, topics::AGENT_DONE).await;
    assert_eq!(calls(&host, "apply").len(), 2);
    assert_eq!(calls(&host, "apply_updates").len(), 2);
    assert_eq!(calls(&host, "schedule").len(), 1);
    assert!(host.live().view().deferred.is_empty());
}

#[tokio::test]
async fn history_bound_manual_and_ephemeral_restart() {
    let host = setup();
    host.respond("app_updater", "state", json!({"running":true}));
    host.live().view().progress = Some("Updating…".into());
    api::mount(&host).await.unwrap();
    assert!(host.live().view().progress.is_none());
    for n in 1..=25 {
        api::handle_event(
            &host,
            topics::UPDATES_CHANGED,
            json!({"manual_plugins":{"item":n.to_string()}}),
        )
        .await
        .unwrap();
    }
    let st = state::load(&host).await.unwrap();
    assert_eq!(st.history.len(), 20);
    assert_eq!(st.history[19].version, "6");
    assert_eq!(st.installed, 0);
    assert!(
        calls(&host, "kv_put")
            .iter()
            .all(|v| v["value"].get("running").is_none())
    );
    let guard = host.live().start().unwrap();
    assert!(host.live().start().is_err());
    drop(guard);
    assert!(host.live().start().is_ok());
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

#[tokio::test]
async fn missing_repositories_do_not_block_managed_updates() {
    let host = setup();
    host.kv
        .lock()
        .unwrap()
        .retain(|(s, _), _| s != services::PLUGIN_REPOS);
    event(&host, AUTO_CHECK_TOPIC).await;
    assert_eq!(calls(&host, "apply").len(), 2);
}

#[tokio::test]
async fn startup_yields_to_manual_work_and_picks_up_held_changes_before_retry() {
    let host = setup();
    api::mount(&host).await.unwrap();
    host.respond(
        services::PLUGIN_REPOS,
        "operations",
        json!({"updating":["one"]}),
    );
    event(&host, AUTO_CHECK_TOPIC).await;
    assert!(calls(&host, "apply").is_empty());
    assert_eq!(calls(&host, "schedule").last().unwrap()["delay_ms"], 30_000);
    host.respond(services::PLUGIN_REPOS, "operations", json!({}));
    host.respond(
        PROVIDER,
        "check",
        json!({"ok":true,"outcome":"deferred_busy"}),
    );
    event(&host, AUTO_CHECK_TOPIC).await;
    assert_eq!(host.live().view().deferred.len(), 2);
    event(&host, topics::AGENT_DONE).await;
    pin(&host).await;
    host.respond(PROVIDER, "check", json!({"ok":true}));
    event(&host, RETRY_TOPIC).await;
    assert_eq!(
        calls(&host, "apply"),
        [json!({"id":"engine","background":true})]
    );
}

#[tokio::test]
async fn owner_scoped_reconciliation_respects_eligibility_and_global_policy() {
    let host = setup();
    host.respond(services::KERNEL_CONTROL,"status",json!({"active_services":[PROVIDER],"plugins":[{"id":"owner","state":"Active","provides":[PROVIDER]}]}));
    let update = |owner: &str| {
        api::dispatch(
            &host,
            UI_SERVICE,
            "update_components",
            json!({"owner":owner,"count":1}),
        )
    };
    update("other").await.unwrap();
    assert!(calls(&host, "apply").is_empty());
    pin(&host).await;
    update("owner").await.unwrap();
    assert_eq!(calls(&host, "apply").len(), 1);
    ui_action(&host, "set_auto_update", json!({"checked":false})).await;
    update("owner").await.unwrap();
    assert_eq!(calls(&host, "apply").len(), 1);
}

#[tokio::test]
async fn failed_checks_are_visible_without_recording_false_success() {
    let host = setup();
    host.respond(PROVIDER, "check", json!({"ok":false,"outcome":"failed"}));
    host.respond(
        services::PLUGIN_REPOS,
        "apply_updates",
        json!({"updated":{}}),
    );
    event(&host, AUTO_CHECK_TOPIC).await;
    assert!(calls(&host, "apply").is_empty());
    assert!(state::load(&host).await.unwrap().history.is_empty());
    assert!(
        slot(&host, SETTINGS_SLOT)
            .await
            .to_string()
            .contains("Failed")
    );
}

#[tokio::test]
async fn a_changed_receipt_postpones_startup_until_manual_updates_settle() {
    let host = setup();
    host.respond(
        services::PLUGIN_REPOS,
        "operations",
        json!({"revision":"a"}),
    );
    api::mount(&host).await.unwrap();
    host.respond(
        services::PLUGIN_REPOS,
        "operations",
        json!({"revision":"b"}),
    );
    event(&host, AUTO_CHECK_TOPIC).await;
    assert!(calls(&host, "refresh_inventory").is_empty());
    let timers = calls(&host, "schedule");
    assert_eq!(timers[2]["topic"], AUTO_CHECK_TOPIC);
    assert_eq!(timers[2]["delay_ms"], 30_000);
    event(&host, AUTO_CHECK_TOPIC).await;
    assert_eq!(calls(&host, "apply_updates").len(), 1);
}

#[tokio::test]
async fn per_item_toggle_without_checked_flips_held_state_and_plugin_update_reconciles_owned_components()
{
    let host = setup();
    host.respond(
        services::KERNEL_CONTROL,
        "status",
        json!({"active_services":[PROVIDER],"plugins":[{"id":"one","state":"Active","provides":[PROVIDER]}]}),
    );
    host.respond(services::PLUGIN_REPOS, "update_plugin", json!({"updated":{"one":"2"}}));
    let key = "component:service.update_provider.demo:held";
    assert!(ui_action(&host, "set_auto_update", json!({"key":key})).await.ok);
    assert!(state::load(&host).await.unwrap().held.contains(key));
    assert!(ui_action(&host, "set_auto_update", json!({"key":key})).await.ok);
    assert!(!state::load(&host).await.unwrap().held.contains(key));
    assert!(ui_action(&host, "set_auto_update", json!({"key":key})).await.ok);
    host.live().view().failed.insert("plugin:one".into());
    assert!(ui_action(&host, "update_plugin", json!({"id":"one"})).await.ok);
    assert!(!host.live().view().failed.contains("plugin:one"));
    assert_eq!(
        calls(&host, "update_plugin"),
        [json!({"plugin_id":"one","skip_reconcile":true})]
    );
    assert_eq!(
        calls(&host, "apply"),
        [json!({"id":"engine","background":true})]
    );
}

#[tokio::test]
async fn manual_check_publishes_desktop_before_independent_component_failures() {
    let host = setup();
    host.set_env(appimage_env("0.1.20"));
    host.set_update(Some(sample_update("0.1.20", "0.1.21")));
    host.respond(
        services::KERNEL_CONTROL,
        "call_parallel",
        json!([{"Err":"timeout"},{"Ok":{"ok":false}},{"Ok":{"ok":true}}]),
    );
    assert!(ui_action(&host, "check_updates", Value::Null).await.ok);
    let calls = host.calls.lock().unwrap().clone();
    let index = |method: &str| calls.iter().position(|(_, m, _)| m == method).unwrap();
    assert!(index("check_update") < index("refresh_inventory"));
    assert!(index("kv_put") < index("list"));
    let checks = &calls[index("call_parallel")].2;
    assert_eq!(checks.as_array().unwrap().len(), 3);
    assert_eq!(checks[0]["method"], "check");
    assert_eq!(
        checks[0]["input"],
        json!({"id":"engine","background":false})
    );
    let view = host.live().view().clone();
    assert!(view.progress.is_none() && view.active.is_empty());
    assert_eq!(view.failed.len(), 2);
    assert!(
        !view
            .failed
            .contains(&format!("component:{PROVIDER}:custom"))
    );
    let page = slot(&host, SETTINGS_SLOT).await.to_string();
    assert!(page.contains("v0.1.21 is available") && page.contains("install_update"));
    assert!(page.contains("Check now"));
}

#[tokio::test]
async fn older_hosts_keep_the_desktop_offer_without_retrying_unbounded_component_checks() {
    let host = setup();
    host.set_env(appimage_env("1"));
    host.set_update(Some(sample_update("1", "2")));
    assert!(ui_action(&host, "check_updates", Value::Null).await.ok);
    assert!(calls(&host, "check").is_empty());
    assert!(host.live().view().failed.is_empty());
    assert!(host.take_emitted().iter().any(|(_, event)| {
        event["notice"]["message"]
            .as_str()
            .is_some_and(|text| text.contains("Update the desktop app"))
    }));
    assert!(
        slot(&host, SETTINGS_SLOT)
            .await
            .to_string()
            .contains("install_update")
    );
}
