#![allow(clippy::unwrap_used, clippy::expect_used)]

mod updates;

use std::collections::HashMap;
use std::sync::Mutex;

use nacho_contracts::app_update::{AppEnvironment, AvailableUpdate, CheckUpdateRes, InstallKind};
use nacho_contracts::services;
use nacho_contracts::storage::{KvGetReq, KvGetRes, KvPutReq};
use nacho_contracts::topics;
use nacho_contracts::ui::{UiActionReq, UiActionRes, UiSlotUpdatedEvent, UiSurface};
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{
    DEFAULT_FEED_URL, ID, SETTINGS_SLOT, SIDEBAR_FOOTER_COMPACT_SLOT, SIDEBAR_FOOTER_SLOT,
    SIDEBAR_UPDATES_COMPACT_ID, SIDEBAR_UPDATES_ID, STATUS_BAR_SLOT, UI_SERVICE,
};
use crate::state::UpdaterState;

struct MockHost {
    kv: Mutex<HashMap<(String, String), Value>>,
    env: Mutex<AppEnvironment>,
    next_update: Mutex<Option<AvailableUpdate>>,
    calls: Mutex<Vec<(String, String, Value)>>,
    emitted: Mutex<Vec<(String, Value)>>,
}

impl MockHost {
    fn new(env: AppEnvironment) -> Self {
        Self {
            kv: Mutex::new(HashMap::new()),
            env: Mutex::new(env),
            next_update: Mutex::new(None),
            calls: Mutex::new(Vec::new()),
            emitted: Mutex::new(Vec::new()),
        }
    }

    fn respond(&self, service: &str, method: &str, value: Value) {
        self.kv
            .lock()
            .unwrap()
            .insert((service.into(), method.into()), value);
    }

    fn set_update(&self, update: Option<AvailableUpdate>) {
        *self.next_update.lock().unwrap() = update;
    }

    fn set_env(&self, env: AppEnvironment) {
        *self.env.lock().unwrap() = env;
    }

    fn take_emitted(&self) -> Vec<(String, Value)> {
        std::mem::take(&mut *self.emitted.lock().unwrap())
    }
}

impl Host for MockHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        self.calls
            .lock()
            .unwrap()
            .push((service.to_owned(), method.to_owned(), input.clone()));
        let res = match (service, method) {
            (services::STORAGE, "kv_get") => {
                let req: KvGetReq = serde_json::from_value(input).unwrap();
                let value = self
                    .kv
                    .lock()
                    .unwrap()
                    .get(&(req.namespace, req.key))
                    .cloned();
                Ok(serde_json::to_value(KvGetRes { value }).unwrap())
            }
            (services::STORAGE, "kv_put") => {
                let req: KvPutReq = serde_json::from_value(input).unwrap();
                self.kv
                    .lock()
                    .unwrap()
                    .insert((req.namespace, req.key), req.value);
                Ok(Value::Null)
            }
            (services::APP_UPDATE, "get_environment") => {
                Ok(serde_json::to_value(self.env.lock().unwrap().clone()).unwrap())
            }
            (services::APP_UPDATE, "check_update") => {
                let res = CheckUpdateRes {
                    env: self.env.lock().unwrap().clone(),
                    update: self.next_update.lock().unwrap().clone(),
                };
                Ok(serde_json::to_value(res).unwrap())
            }
            (services::TIMER, "schedule" | "cancel_owner") => Ok(Value::Null),
            ("service.ui.shell", "register_settings_section" | "register_slot_provider") => {
                Ok(Value::Null)
            }
            _ => self
                .kv
                .lock()
                .unwrap()
                .get(&(service.into(), method.into()))
                .cloned()
                .ok_or_else(|| {
                    HostError::new("unknown_method", format!("unexpected call {service}.{method}"))
                }),
        };
        Box::pin(async move {
            if method == "check_update" {
                tokio::task::yield_now().await;
            }
            res
        })
    }

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<(), HostError>> {
        self.emitted.lock().unwrap().push((topic.to_owned(), data));
        Box::pin(async { Ok(()) })
    }
}

fn appimage_env(version: &str) -> AppEnvironment {
    AppEnvironment {
        current_version: version.to_owned(),
        target: Some("linux-x86_64".to_owned()),
        install_kind: InstallKind::AppImage,
        self_update_supported: true,
        managed_hint: None,
    }
}

fn sample_update(current: &str, version: &str) -> AvailableUpdate {
    AvailableUpdate {
        current_version: current.to_owned(),
        version: version.to_owned(),
        pub_date: Some("2026-12-11T15:00:00Z".to_owned()),
        notes: Some("Release highlights".to_owned()),
        target: "linux-x86_64".to_owned(),
        format: "appimage".to_owned(),
        download_url: "https://example.com/Nacho.AppImage".to_owned(),
    }
}

async fn ui_action(host: &MockHost, action_id: &str, payload: Value) -> UiActionRes {
    let req = UiActionReq {
        surface_id: "nacho.app-updater.settings".to_owned(),
        plugin_id: ID.to_owned(),
        service: UI_SERVICE.to_owned(),
        action_id: action_id.to_owned(),
        payload,
    };
    let val = api::dispatch(host, UI_SERVICE, "ui_action", serde_json::to_value(req).unwrap())
        .await
        .unwrap();
    serde_json::from_value(val).unwrap()
}

#[tokio::test]
async fn persists_config_from_fields_and_text_input_submit() {
    let host = MockHost::new(appimage_env("0.1.0"));
    api::mount(&host).await.unwrap();
    assert!(
        host.calls
            .lock()
            .unwrap()
            .iter()
            .any(|(svc, method, _)| svc == services::TIMER && method == "schedule")
    );

    let res = ui_action(
        &host,
        "save_config",
        json!({
            "fields": {
                "app_updater_feed_url": "https://updates.example.com/latest.json",
                "app_updater_pubkey": "dGVzdC1wdWJrZXk="
            }
        }),
    )
    .await;
    assert!(res.ok);

    let st: UpdaterState =
        serde_json::from_value(api::dispatch(&host, UI_SERVICE, "get_state", Value::Null).await.unwrap())
            .unwrap();
    assert_eq!(st.feed_url, "https://updates.example.com/latest.json");
    assert_eq!(st.pubkey, "dGVzdC1wdWJrZXk=");

    let enter_res = ui_action(
        &host,
        "save_config",
        json!({
            "field_id": "app_updater_feed_url",
            "value": "https://beta.example.com/latest.json"
        }),
    )
    .await;
    assert!(enter_res.ok);

    let st: UpdaterState =
        serde_json::from_value(api::dispatch(&host, UI_SERVICE, "get_state", Value::Null).await.unwrap())
            .unwrap();
    assert_eq!(st.feed_url, "https://beta.example.com/latest.json");
    assert_eq!(st.pubkey, "dGVzdC1wdWJrZXk=");

    let reset = ui_action(&host, "reset_feed", Value::Null).await;
    assert!(reset.ok);
    let st: UpdaterState =
        serde_json::from_value(api::dispatch(&host, UI_SERVICE, "get_state", Value::Null).await.unwrap())
            .unwrap();
    assert_eq!(st.feed_url, DEFAULT_FEED_URL);
}

#[tokio::test]
async fn check_update_persists_renders_banner_emits_slot_ids_and_clears_after_upgrade() {
    let host = MockHost::new(appimage_env("0.1.0"));
    host.set_update(Some(sample_update("0.1.0", "0.2.0")));
    api::mount(&host).await.unwrap();
    let _ = host.take_emitted();

    let check = ui_action(&host, "check_updates", Value::Null).await;
    assert!(check.ok);

    let emitted = host.take_emitted();
    let slots: Vec<String> = emitted
        .iter()
        .filter(|(topic, _)| topic == topics::UI_SLOT_UPDATED)
        .filter_map(|(_, val)| serde_json::from_value::<UiSlotUpdatedEvent>(val.clone()).ok())
        .filter_map(|ev| ev.slot_id)
        .collect();
    assert!(slots.contains(&SETTINGS_SLOT.to_owned()));
    assert!(slots.contains(&SIDEBAR_FOOTER_SLOT.to_owned()));
    assert!(slots.contains(&SIDEBAR_FOOTER_COMPACT_SLOT.to_owned()));

    let legacy_bar = api::dispatch(&host, UI_SERVICE, "render_ui", json!({ "slot": STATUS_BAR_SLOT }))
        .await
        .unwrap();
    assert!(legacy_bar.is_null());

    let strip = api::dispatch(&host, UI_SERVICE, "render_ui", json!({ "slot": SIDEBAR_FOOTER_SLOT }))
        .await
        .unwrap();
    let surface: UiSurface = serde_json::from_value(strip).unwrap();
    assert_eq!(surface.id, SIDEBAR_UPDATES_ID);

    let compact = api::dispatch(
        &host,
        UI_SERVICE,
        "render_ui",
        json!({ "slot": SIDEBAR_FOOTER_COMPACT_SLOT }),
    )
    .await
    .unwrap();
    let compact_surface: UiSurface = serde_json::from_value(compact).unwrap();
    assert_eq!(compact_surface.id, SIDEBAR_UPDATES_COMPACT_ID);

    let dismiss = ui_action(&host, "dismiss_banner", Value::Null).await;
    assert!(dismiss.ok);
    let hidden = api::dispatch(&host, UI_SERVICE, "render_ui", json!({ "slot": SIDEBAR_FOOTER_SLOT }))
        .await
        .unwrap();
    assert!(hidden.is_null());
    let hidden_compact = api::dispatch(
        &host,
        UI_SERVICE,
        "render_ui",
        json!({ "slot": SIDEBAR_FOOTER_COMPACT_SLOT }),
    )
    .await
    .unwrap();
    assert!(hidden_compact.is_null());

    host.set_env(appimage_env("0.2.0"));
    api::mount(&host).await.unwrap();
    let st: UpdaterState =
        serde_json::from_value(api::dispatch(&host, UI_SERVICE, "get_state", Value::Null).await.unwrap())
            .unwrap();
    assert!(st.available.is_none());
}

#[tokio::test]
async fn managed_progress_keeps_cached_siblings_visible_in_settings() {
    let host = MockHost::new(appimage_env("0.1.0"));
    api::mount(&host).await.unwrap();
    let provider = "service.update_provider.test";
    host.respond(
        services::KERNEL_CONTROL,
        "status",
        json!({"active_services":[provider]}),
    );
    host.respond(
        provider,
        "list",
        json!([
            {"id":"a","label":"First component","category":"Runtime","target":"A","status":"updating"},
            {"id":"b","label":"Sibling component","category":"Tool","target":"B","status":"current"}
        ]),
    );
    for running in [true, false] {
        let message = if running {
            "Updating runtime…"
        } else {
            "Failed: runtime busy"
        };
        host.respond(
            services::PLUGIN_REPOS,
            "get_update_notice",
            json!({
                "message":message, "running":running, "warning":!running,
            }),
        );
        for slot in [
            SETTINGS_SLOT,
            SIDEBAR_FOOTER_SLOT,
            SIDEBAR_FOOTER_COMPACT_SLOT,
        ] {
            let view = api::dispatch(&host, UI_SERVICE, "render_ui", json!({"slot":slot}))
                .await
                .unwrap();
            let rendered = view.to_string();
            assert!(rendered.contains(if running {
                "spinner"
            } else {
                "dismiss_update_notice"
            }));
            if slot != SIDEBAR_FOOTER_COMPACT_SLOT {
                assert!(rendered.contains(message));
            }
            if slot == SETTINGS_SLOT {
                assert!(rendered.contains("First component"));
                assert!(rendered.contains("Sibling component"));
            }
        }
    }
    let calls = host.calls.lock().unwrap();
    let lists: Vec<_> = calls.iter().filter(|(s, _, _)| s == provider).collect();
    assert_eq!(lists.len(), 2);
    assert!(
        lists
            .iter()
            .all(|(_, method, req)| method == "list" && req["cached_only"] == true)
    );
}
