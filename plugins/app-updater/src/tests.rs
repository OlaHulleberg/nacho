#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::host::Live;

use std::collections::HashMap;
use std::sync::Mutex;

use nacho_contracts::app_update::{AppEnvironment, AvailableUpdate, CheckUpdateRes, InstallKind};
use nacho_contracts::services;
use nacho_contracts::storage::{KvGetReq, KvGetRes, KvPutReq};
use nacho_contracts::ui::{UiActionReq, UiActionRes};
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{ID, UI_SERVICE};

struct MockHost {
    live: Live,
    kv: Mutex<HashMap<(String, String), Value>>,
    env: Mutex<AppEnvironment>,
    next_update: Mutex<Option<AvailableUpdate>>,
    install_error: Mutex<Option<HostError>>,
    calls: Mutex<Vec<(String, String, Value)>>,
    emitted: Mutex<Vec<(String, Value)>>,
}

impl MockHost {
    fn new(env: AppEnvironment) -> Self {
        Self {
            live: Live::default(),
            kv: Mutex::new(HashMap::new()),
            env: Mutex::new(env),
            next_update: Mutex::new(None),
            install_error: Mutex::new(None),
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

    fn response(&self, service: &str, method: &str) -> Result<Value, HostError> {
        if method == "install_update"
            && let Some(error) = self.install_error.lock().unwrap().take()
        {
            return Err(error);
        }
        self.kv
            .lock()
            .unwrap()
            .get(&(service.into(), method.into()))
            .cloned()
            .ok_or_else(|| {
                HostError::new(
                    "unknown_method",
                    format!("unexpected call {service}.{method}"),
                )
            })
    }

    fn set_update(&self, update: Option<AvailableUpdate>) {
        *self.next_update.lock().unwrap() = update;
    }
}

impl Host for MockHost {
    fn live(&self) -> &Live {
        &self.live
    }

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
            _ => self.response(service, method),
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
    let val = api::dispatch(
        host,
        UI_SERVICE,
        "ui_action",
        serde_json::to_value(req).unwrap(),
    )
    .await
    .unwrap();
    serde_json::from_value(val).unwrap()
}

mod android;
mod coordinator;
mod queue;

fn calls(host: &MockHost, method: &str) -> Vec<Value> {
    host.calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, m, _)| m == method)
        .map(|(_, _, v)| v.clone())
        .collect()
}
