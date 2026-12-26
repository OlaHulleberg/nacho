use std::sync::Mutex;

use nacho_contracts::{services, topics};
use nacho_sdk::poll_once;
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{ID, LIMITS_KEY, REFRESH_LIMITS_TOPIC, STATE_KEY, SURFACE_ID};

#[derive(Default)]
struct State {
    kv: Value,
    timers: Vec<Value>,
    slots: usize,
    probes: usize,
}

#[derive(Default)]
struct TestHost {
    updates: crate::updates::RecordUpdates,
    state: Mutex<State>,
    no_timer: bool,
    fail_probe: bool,
}

impl Host for TestHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        Box::pin(async move {
            let mut state = self.state.lock().unwrap();
            match (service, method) {
                (services::STORAGE, "kv_get") => {
                    Ok(json!({"value": state.kv[input["key"].as_str().unwrap()]}))
                }
                (services::STORAGE, "kv_put") => {
                    state.kv[input["key"].as_str().unwrap()] = input["value"].clone();
                    Ok(Value::Null)
                }
                (services::TIMER, "schedule") if !self.no_timer => {
                    state.timers.push(input["payload"].clone());
                    Ok(Value::Null)
                }
                (services::ACP_REMOTE, "read_usage_limits") => {
                    state.probes += 1;
                    if self.fail_probe {
                        return Err(HostError::new("offline", "offline"));
                    }
                    Ok(json!({"snapshots":[{"source_id":"test","source_label":"Test"}]}))
                }
                _ => Err(HostError::new("unsupported", method)),
            }
        })
    }

    fn emit<'a>(&'a self, topic: &'a str, _: Value) -> HostFuture<'a, Result<(), HostError>> {
        Box::pin(async move {
            if topic == topics::UI_SLOT_UPDATED {
                self.state.lock().unwrap().slots += 1;
            }
            Ok(())
        })
    }
}

impl TestHost {
    fn dispatch(&self, method: &str, input: Value) -> Value {
        poll_once(api::dispatch(
            self,
            &self.updates,
            services::USAGE,
            method,
            input,
        ))
        .unwrap()
        .unwrap()
    }

    fn fire(&self) {
        let timer = self.state.lock().unwrap().timers.pop().unwrap();
        self.event(REFRESH_LIMITS_TOPIC, timer);
    }

    fn refresh(&self) -> Value {
        let req = json!({
            "service": services::USAGE, "plugin_id": ID, "surface_id": SURFACE_ID,
            "action_id": "refresh", "payload": {"force":true, "defer":true}
        });
        self.dispatch("ui_action", req)
    }

    fn event(&self, topic: &str, data: Value) {
        poll_once(api::on_event(self, &self.updates, topic, data))
            .unwrap()
            .unwrap();
    }
}

#[test]
fn refresh_acknowledges_before_probing_and_coalesces_repeat_clicks() {
    let host = TestHost::default();
    assert_eq!(host.refresh()["data"]["refreshing"], true);
    assert_eq!(host.refresh()["ok"], true);
    let loading = host.dispatch("render_ui", Value::Null).to_string();
    assert!(loading.contains("Refreshing…"));
    {
        let state = host.state.lock().unwrap();
        assert_eq!(state.probes, 0);
        assert_eq!(state.timers.len(), 1);
        assert_eq!(state.timers[0]["auto"], false);
        assert_eq!(state.timers[0]["force"], true);
    }
    host.fire();
    let rendered = host.dispatch("render_ui", Value::Null).to_string();
    assert!(rendered.contains("Test"));
    assert!(!rendered.contains("Refreshing…"));
    let state = host.state.lock().unwrap();
    assert_eq!(state.probes, 1);
    assert_eq!(state.slots, 2);
    assert!(state.timers.is_empty());
}

#[test]
fn manual_failure_retains_cached_limits_and_surfaces_error() {
    let host = TestHost {
        fail_probe: true,
        ..TestHost::default()
    };
    host.state.lock().unwrap().kv[LIMITS_KEY] = json!({
        "snapshots":[{"source_id":"old","source_label":"Cached"}]
    });
    host.refresh();
    host.fire();
    let rendered = host.dispatch("render_ui", Value::Null).to_string();
    assert!(rendered.contains("Cached"));
    assert!(rendered.contains("Could not refresh limits"));
    assert!(!rendered.contains("Refreshing…"));
    assert!(host.state.lock().unwrap().timers.is_empty());
}

#[test]
fn missing_timer_leaves_manual_refresh_available() {
    let host = TestHost {
        no_timer: true,
        ..TestHost::default()
    };
    let rendered = host.dispatch("render_ui", Value::Null).to_string();
    assert!(!rendered.contains("Refreshing…"));
    assert_eq!(host.refresh()["data"]["snapshots"], 1);
    assert_eq!(host.state.lock().unwrap().probes, 1);
}

#[test]
fn only_record_bursts_on_limits_are_coalesced() {
    let host = TestHost::default();
    let replay = || {
        host.event(
            topics::USAGE_UPDATED,
            json!({"session_id":"s","replayed":true}),
        )
    };
    for _ in 0..100 {
        replay();
    }
    assert_eq!(host.state.lock().unwrap().slots, 1);
    host.event(topics::USAGE_UPDATED, json!({"source_id":"test"}));
    assert_eq!(host.state.lock().unwrap().slots, 2);
    for tab in ["cost", "tokens"] {
        host.state.lock().unwrap().kv[STATE_KEY] = json!({"tab":tab});
        replay();
        replay();
    }
    assert_eq!(host.state.lock().unwrap().slots, 6);
}

#[test]
fn opening_stale_limits_schedules_once_and_refreshes_the_empty_state() {
    let host = TestHost::default();
    let empty = host.dispatch("render_ui", Value::Null).to_string();
    assert!(empty.contains("usage-empty-refresh"));
    assert!(empty.contains("\"defer\":true"));
    host.dispatch("render_ui", Value::Null);
    {
        let state = host.state.lock().unwrap();
        assert_eq!(state.probes, 0);
        assert_eq!(state.timers.len(), 1);
        assert_eq!(state.timers[0]["auto"], true);
    }
    host.fire();
    let loaded = host.dispatch("render_ui", Value::Null).to_string();
    assert!(loaded.contains("usage-refresh"));
    assert!(loaded.contains("\"defer\":true"));
    assert!(host.state.lock().unwrap().timers.is_empty());
}
