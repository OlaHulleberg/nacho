mod contrast;

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Mutex;

use nacho_contracts::services;
use nacho_contracts::storage::{KvGetReq, KvPutReq};
use nacho_contracts::ui::{SetThemePatchReq, UiActionRes};
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::SERVICE;

#[derive(Default)]
struct FakeHost {
    store: Mutex<BTreeMap<(String, String), Value>>,
    themes: Mutex<Vec<SetThemePatchReq>>,
}

impl FakeHost {
    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match (service, method) {
            (services::STORAGE, "kv_get") => self.kv_get(input),
            (services::STORAGE, "kv_put") => self.kv_put(input),
            (services::UI, "set_theme_patch") => self.set_theme(input),
            _ => Err(HostError::new("unknown", "unknown call")),
        }
    }

    fn kv_get(&self, input: Value) -> Result<Value, HostError> {
        let request: KvGetReq = decode(input)?;
        let store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let value = store.get(&(request.namespace, request.key)).cloned();
        Ok(json!({ "value": value }))
    }

    fn kv_put(&self, input: Value) -> Result<Value, HostError> {
        let request: KvPutReq = decode(input)?;
        self.store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert((request.namespace, request.key), request.value);
        Ok(Value::Null)
    }

    fn set_theme(&self, input: Value) -> Result<Value, HostError> {
        let request: SetThemePatchReq = decode(input)?;
        self.themes
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(request);
        Ok(Value::Null)
    }

    fn last_theme(&self) -> Option<SetThemePatchReq> {
        self.themes
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .last()
            .cloned()
    }
}

impl Host for FakeHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        let result = self.handle(service, method, input);
        Box::pin(async move { result })
    }
}

fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    loop {
        if let std::task::Poll::Ready(value) = future.as_mut().poll(&mut context) {
            return value;
        }
    }
}

fn decode<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, HostError> {
    serde_json::from_value(value).map_err(|error| HostError::new("decode", error.to_string()))
}

#[allow(clippy::unwrap_used)]
fn toggle(host: &FakeHost) -> UiActionRes {
    let request = json!({
        "surface_id": "theme",
        "plugin_id": "nacho.ui.theme-obsidian",
        "service": SERVICE,
        "action_id": "toggle_mode",
        "payload": {},
    });
    let value = block_on(api::dispatch(host, SERVICE, "ui_action", request)).unwrap();
    serde_json::from_value(value).unwrap()
}

#[test]
fn mount_applies_obsidian_dark_by_default() {
    let host = FakeHost::default();
    block_on(api::mount(&host)).expect("mount");
    let theme = host.last_theme().expect("theme");
    assert_eq!(theme.patch.mode.as_deref(), Some("dark"));
    assert_eq!(theme.patch.canvas.as_deref(), Some("#121317"));
    assert_eq!(theme.patch.panel.as_deref(), Some("#0F1014"));
    assert_eq!(theme.patch.accent.as_deref(), Some("#EF9869"));
    assert_eq!(theme.patch.radius, Some(10));
}

#[test]
fn toggle_mode_switches_to_editorial_light() {
    let host = FakeHost::default();
    let response = toggle(&host);
    assert!(response.ok);
    assert_eq!(response.data["theme_mode"], "light");
    let theme = host.last_theme().expect("theme");
    assert_eq!(theme.patch.mode.as_deref(), Some("light"));
    assert_eq!(theme.patch.canvas.as_deref(), Some("#FDFCF9"));
    assert_eq!(theme.patch.accent.as_deref(), Some("#9E3A09"));
}

#[test]
fn toggle_mode_round_trips_back_to_dark() {
    let host = FakeHost::default();
    toggle(&host);
    toggle(&host);
    assert_eq!(
        host.last_theme().expect("theme").patch.mode.as_deref(),
        Some("dark")
    );
    let studio = host
        .store
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(&("ui_state".to_owned(), "studio".to_owned()))
        .cloned()
        .unwrap_or(Value::Null);
    assert_eq!(studio["theme_mode"], "dark");
}

#[test]
fn unknown_action_reports_failure() {
    let host = FakeHost::default();
    let request = json!({
        "surface_id": "theme",
        "plugin_id": "nacho.ui.theme-obsidian",
        "service": SERVICE,
        "action_id": "nope",
        "payload": {},
    });
    #[allow(clippy::unwrap_used)]
    let value = block_on(api::dispatch(&host, SERVICE, "ui_action", request)).unwrap();
    #[allow(clippy::unwrap_used)]
    let response: UiActionRes = serde_json::from_value(value).unwrap();
    assert!(!response.ok);
}

#[test]
fn switching_and_remounting_publish_one_base_patch_and_preserve_other_preferences() {
    let host = FakeHost::default();
    let key = ("ui_state".to_owned(), "studio".to_owned());
    let overlay = json!({"open": true, "query": "draft"});
    host.store.lock().unwrap().insert(
        key.clone(),
        json!({"theme_mode": "light", "overlay": overlay}),
    );

    block_on(api::mount(&host)).expect("initial mount");
    assert!(toggle(&host).ok);
    block_on(api::mount(&host)).expect("remount");

    let themes = host.themes.lock().unwrap();
    assert_eq!(themes.len(), 3);
    for request in themes.iter() {
        assert_eq!(request.plugin_id, crate::manifest::ID);
        assert_eq!(request.priority, 0);
    }
    assert_eq!(themes[0].patch.canvas.as_deref(), Some("#FDFCF9"));
    assert_eq!(themes[1].patch.canvas.as_deref(), Some("#121317"));
    assert_eq!(themes[1].patch, themes[2].patch);
    assert_eq!(host.store.lock().unwrap()[&key]["overlay"], overlay);
}
