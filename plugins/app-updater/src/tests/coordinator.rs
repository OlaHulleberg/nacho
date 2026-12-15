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
async fn manual_check_runs_single_parallel_batch_and_emits_only_scoped_events() {
    let host = setup();
    host.set_env(appimage_env("0.1.20"));
    host.set_update(Some(sample_update("0.1.20", "0.1.21")));
    let desktop_res = serde_json::to_value(CheckUpdateRes {
        env: appimage_env("0.1.20"),
        update: Some(sample_update("0.1.20", "0.1.21")),
    })
    .unwrap();
    host.respond(
        services::KERNEL_CONTROL,
        "call_parallel",
        json!([
            {"Ok": desktop_res},
            {"Ok": inventory()},
            {"Ok": {"ok": true, "outcome": "applied", "items": [
                {"id": "engine", "ok": false, "outcome": "failed"},
                {"id": "held", "ok": false, "outcome": "failed"},
                {"id": "custom", "ok": true, "outcome": "up_to_date"}
            ]}}
        ]),
    );
    let _ = host.take_emitted();
    assert!(ui_action(&host, "check_updates", Value::Null).await.ok);
    let calls = host.calls.lock().unwrap().clone();
    assert!(calls.iter().any(|(s, m, v)| s == PROVIDER && m == "list" && v["cached_only"] == true));
    let parallel_calls: Vec<_> = calls
        .iter()
        .filter(|(s, m, _)| s == services::KERNEL_CONTROL && m == "call_parallel")
        .collect();
    assert_eq!(parallel_calls.len(), 1);
    let batch = parallel_calls[0].2.as_array().unwrap();
    assert_eq!(batch.len(), 3);
    assert_eq!((&batch[0]["service"], &batch[0]["method"]), (&json!(services::APP_UPDATE), &json!("check_update")));
    assert_eq!((&batch[1]["service"], &batch[1]["method"]), (&json!(services::PLUGIN_REPOS), &json!("refresh_inventory")));
    assert_eq!((&batch[2]["service"], &batch[2]["method"]), (&json!(PROVIDER), &json!("check")));
    assert_eq!(batch[2]["input"], json!({"id":"*","background":false,"ids":["custom","held","engine"]}));
    let view = host.live().view().clone();
    assert!(view.progress.is_none() && view.active.is_empty());
    assert_eq!(view.failed.len(), 2);
    assert!(!view.failed.contains(&format!("component:{PROVIDER}:custom")));
    let emitted = host.take_emitted();
    assert!(emitted.iter().any(|(t, _)| t == topics::UI_SLOT_UPDATED));
    assert!(emitted.iter().any(|(t, _)| t == topics::UPDATES_CHANGED));
    assert!(emitted.iter().all(|(t, _)| t != topics::UI_UPDATED));
    let page = slot(&host, SETTINGS_SLOT).await.to_string();
    assert!(page.contains("v0.1.21 is available") && page.contains("install_update"));
    assert!(page.contains("Check now"));
}

#[tokio::test]
async fn manual_check_falls_back_when_provider_rejects_wildcard_and_parallelizes_multi_provider_list()
{
    let host = setup();
    let second = "service.update_provider.second";
    host.respond(
        services::KERNEL_CONTROL,
        "status",
        json!({"active_services":[PROVIDER, second]}),
    );
    host.set_env(appimage_env("0.1.20"));
    let list_a = json!([
        {"id":"engine","label":"Engine","category":"Runtime","target":"Local","auto_update":true,"can_apply":true,"status":"current"}
    ]);
    let list_b = json!([
        {"id":"proxy","label":"Proxy","category":"Daemon","target":"Remote","auto_update":true,"can_apply":true,"status":"current"}
    ]);
    host.respond(
        services::KERNEL_CONTROL,
        "call_parallel",
        json!([{"Ok": list_a}, {"Ok": list_b}]),
    );
    let entries = crate::managed::list(&host, true, None).await;
    assert_eq!(entries.len(), 2);
    let list_parallel = host
        .calls
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find(|(s, m, _)| s == services::KERNEL_CONTROL && m == "call_parallel")
        .unwrap()
        .2
        .clone();
    assert_eq!(list_parallel.as_array().unwrap().len(), 2);
    assert_eq!(list_parallel[0]["method"], "list");
    assert_eq!(list_parallel[1]["method"], "list");

    let groups = crate::managed::check_groups(&entries);
    let fallback = crate::managed::apply_batch_results(
        &host,
        &groups,
        &[
            Err("plugin error [unknown_item]: unknown id *".to_owned()),
            Ok(json!({"ok": true, "outcome": "up_to_date"})),
        ],
    );
    assert_eq!(fallback.len(), 1);
    assert_eq!(fallback[0].item.id, "proxy");
    host.respond(
        services::KERNEL_CONTROL,
        "call_parallel",
        json!([{"Ok": {"ok": true, "outcome": "up_to_date"}}]),
    );
    crate::managed::run_fallback_checks(&host, &fallback).await;
    assert!(host.live().view().failed.is_empty());
}

#[tokio::test]
async fn background_reconcile_skips_remote_policy_items() {
    for topic in [AUTO_CHECK_TOPIC, PERIODIC_TOPIC] {
        let host = setup();
        host.respond(
            PROVIDER,
            "list",
            json!([
                {"id":"engine","label":"Engine","category":"Runtime","target":"Local","auto_update":true,"can_apply":true,"status":"available","latest_version":"2"},
                {"id":"remote","label":"Remote","category":"Runtime","target":"Remote","auto_update":true,"can_apply":true,"status":"available","latest_version":"2","remote_auto_update":true}
            ]),
        );
        event(&host, topic).await;
        assert_eq!(
            calls(&host, "apply"),
            [json!({"id":"engine","background":true})]
        );
        assert_eq!(
            calls(&host, "check"),
            [json!({"id":"engine","background":true})]
        );
    }
}

#[tokio::test]
async fn manual_check_still_checks_remote_policy_items() {
    let host = setup();
    host.set_env(appimage_env("0.1.20"));
    host.respond(
        PROVIDER,
        "list",
        json!([{
            "id":"remote","label":"Remote","category":"Runtime","target":"Remote",
            "auto_update":true,"can_apply":true,"status":"current","remote_auto_update":true
        }]),
    );
    let desktop_res = serde_json::to_value(CheckUpdateRes {
        env: appimage_env("0.1.20"),
        update: None,
    })
    .unwrap();
    host.respond(
        services::KERNEL_CONTROL,
        "call_parallel",
        json!([
            {"Ok": desktop_res},
            {"Ok": inventory()},
            {"Ok": {"ok": true, "outcome": "up_to_date"}}
        ]),
    );
    assert!(ui_action(&host, "check_updates", Value::Null).await.ok);
    let calls = host.calls.lock().unwrap().clone();
    let batch = calls
        .iter()
        .rev()
        .find(|(service, method, _)| service == services::KERNEL_CONTROL && method == "call_parallel")
        .unwrap()
        .2
        .as_array()
        .unwrap()
        .clone();
    let provider_call = batch
        .iter()
        .find(|call| call["service"] == PROVIDER)
        .unwrap();
    assert_eq!(provider_call["method"], "check");
    assert_eq!(provider_call["input"]["ids"], json!(["remote"]));
}

#[tokio::test]
async fn toggling_remote_policy_calls_set_policy_without_mutating_local_held() {
    let host = setup();
    let key = format!("component:{PROVIDER}:remote");
    host.respond(
        PROVIDER,
        "list",
        json!([{
            "id":"remote","label":"Remote","category":"Runtime","target":"Remote",
            "auto_update":true,"can_apply":true,"status":"current","remote_auto_update":true
        }]),
    );
    host.respond(PROVIDER, "set_policy", Value::Null);
    let _ = host.take_emitted();
    let disabled = ui_action(
        &host,
        "set_auto_update",
        json!({"key":key,"checked":false}),
    )
    .await;
    assert!(disabled.ok);
    assert_eq!(
        calls(&host, "set_policy"),
        [json!({"id":"remote","enabled":false})]
    );
    assert!(!state::load(&host).await.unwrap().held.contains(&key));
    let emitted = host.take_emitted();
    assert!(emitted.iter().any(|(topic, _)| topic == topics::UI_UPDATED));

    host.respond(
        PROVIDER,
        "list",
        json!([{
            "id":"remote","label":"Remote","category":"Runtime","target":"Remote",
            "auto_update":true,"can_apply":true,"status":"current","remote_auto_update":false
        }]),
    );
    let enabled = ui_action(&host, "set_auto_update", json!({"key":key})).await;
    assert!(enabled.ok);
    assert_eq!(
        calls(&host, "set_policy").last().unwrap(),
        &json!({"id":"remote","enabled":true})
    );
    assert!(!state::load(&host).await.unwrap().held.contains(&key));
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

#[tokio::test]
async fn background_update_components_schedules_timer_instead_of_blocking_caller() {
    let host = setup();
    host.respond(
        services::KERNEL_CONTROL,
        "status",
        json!({"active_services":[PROVIDER],"plugins":[{"id":"owner","state":"Active","provides":[PROVIDER]}]}),
    );
    pin(&host).await;
    let res = api::dispatch(
        &host,
        UI_SERVICE,
        "update_components",
        json!({"count": 3, "owner": "owner", "background": true}),
    )
    .await
    .unwrap();
    assert!(res.is_null());
    assert!(calls(&host, "apply").is_empty());
    let scheduled = host
        .calls
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find(|(service, method, input)| {
            service == services::TIMER
                && method == "schedule"
                && input["topic"] == crate::manifest::COMPONENTS_TOPIC
        })
        .unwrap()
        .2
        .clone();
    assert_eq!(scheduled["payload"]["count"], 3);
    assert_eq!(scheduled["payload"]["owner"], "owner");
    api::handle_event(
        &host,
        crate::manifest::COMPONENTS_TOPIC,
        scheduled["payload"].clone(),
    )
    .await
    .unwrap();
    assert_eq!(calls(&host, "apply").len(), 1);
}
