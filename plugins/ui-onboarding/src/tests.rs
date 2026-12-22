use crate::{
    api,
    host::{Host, HostError, HostFuture, block_on},
    manifest::{ID, SHELL, SURFACE, UI_SERVICE},
};
use nacho_contracts::{services, topics};
use serde_json::{Value, json};
use std::sync::Mutex;

struct Harness(Mutex<Value>);

impl Harness {
    fn new() -> Self {
        Self(Mutex::new(json!({
            "fresh":true,"kv":{},"sessions":[],"providers":[{"key_source":"missing"}],
            "accounts":[{"status":"signed_out"}],"runtimes":[{"id":"local","readiness":"ready"},{"id":"cloudflare","readiness":"needs_auth"}],
            "services":[services::ACP_REMOTE],
            "slots":[
                {"plugin_id":"sync","service":"sync","slot":"onboarding:entry","metadata":{"label":"Cloudflare","runtime_id":"cloudflare","icon":"cloud"}},
                {"plugin_id":"compute","service":"compute","slot":"onboarding:step","metadata":{"label":"Boat.dev","kind":"compute","icon":"boat","requires":services::ACP_REMOTE,"probe_service":"sandbox"}},
                {"plugin_id":"agents","service":"agents","slot":"onboarding:step","metadata":{"label":"Agents","kind":"agents","icon":"agents","requires":services::ACP_REMOTE}}
            ],
            "discover_account":{"status":"NewAccount","account":"Ada","account_id":"abc"},
            "deploy_new_account":{"ok":true},"enroll_existing_account":{"ok":true},
            "sync_now":{"ok":true,"hydrated":true},"connect_worker":{"connected":true},"calls":[],"updates":0,"progress":[]
        })))
    }

    fn data(&self) -> std::sync::MutexGuard<'_, Value> {
        self.0.lock().unwrap()
    }

    fn render(&self) -> Value {
        block_on(api::dispatch(self, UI_SERVICE, "render_ui", Value::Null)).unwrap()
    }

    fn action(&self, id: &str, payload: Value) -> Value {
        let req = json!({"service":UI_SERVICE,"plugin_id":ID,"surface_id":SURFACE,"action_id":id,"payload":payload});
        block_on(api::dispatch(self, UI_SERVICE, "ui_action", req)).unwrap()
    }

    fn click(&self, id: &str) {
        let res = self.action(id, json!({}));
        assert_eq!(res["ok"], true, "{id}: {res}");
    }

    fn finished(&self, runtime: &str) {
        assert!(self.render().is_null());
        let d = self.data();
        assert_eq!(d["kv"]["done"], true);
        assert_eq!(d["default"], runtime);
        assert_eq!(d["navigation"], "new_thread");
        assert!(d["updates"].as_u64().unwrap() > 0);
    }
}

impl Host for Harness {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        let mut d = self.data();
        let output = match (service, method) {
            (services::STORAGE, "meta") => json!({"fresh_install":d["fresh"]}),
            (services::STORAGE, "kv_get") if input["key"] == "progress" => {
                json!({"value":d["active"]})
            }
            (services::STORAGE, "kv_get") => {
                json!({"value":d["kv"][input["key"].as_str().unwrap()]})
            }
            (services::STORAGE, "kv_put") => {
                assert_eq!(input["namespace"], "ui_onboarding");
                if input["key"] == "progress" {
                    assert_eq!(input["ephemeral"], true);
                    assert_eq!(input["lease"]["on_drop"], topics::UI_SLOT_UPDATED);
                    d["progress"]
                        .as_array_mut()
                        .unwrap()
                        .push(input["value"].clone());
                    d["active"] = input["value"].clone();
                } else {
                    d["kv"][input["key"].as_str().unwrap()] = input["value"].clone();
                }
                assert!(input["value"].get("progress").is_none());
                Value::Null
            }
            (services::STORAGE, "kv_delete") => {
                assert_eq!(input["ephemeral"], true);
                assert_eq!(input["key"], "progress");
                d["active"] = Value::Null;
                Value::Null
            }
            (services::SESSION, "list_sessions") => json!({"sessions":d["sessions"]}),
            (services::PROVIDERS, "get_state") => {
                json!({"ready":d["providers_ready"],"providers":d["providers"]})
            }
            (services::ACCOUNTS, "list") => json!({"accounts":d["accounts"]}),
            (services::RUNTIMES, "list") => json!({"runtimes":d["runtimes"]}),
            (services::RUNTIMES, "set_default") => {
                d["default"] = input["runtime_id"].clone();
                Value::Null
            }
            (services::KERNEL_CONTROL, "status") => json!({"active_services":d["services"]}),
            (SHELL, "list_extensions") => json!({"slot_providers":d["slots"]}),
            (SHELL, "get_state") => json!({"theme_mode":d["theme"]}),
            ("service.ui.sidebar", "ui_action") => {
                d["navigation"] = input["action_id"].clone();
                Value::Null
            }
            ("sync" | "compute", "ui_action") => {
                let action = input["action_id"].as_str().unwrap();
                d["calls"].as_array_mut().unwrap().push(json!(action));
                d["last_input"] = input["payload"].clone();
                json!({"ok":true,"data":d[action]})
            }
            ("agents", "onboarding_agents") => json!([{"type":"text","value":"Test agent"}]),
            ("sandbox", "probe_connect") => json!({"cli_state":"authenticated"}),
            _ => panic!("Unexpected call {service}.{method}"),
        };
        Box::pin(async move { Ok(output) })
    }

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<(), HostError>> {
        assert_eq!(topic, topics::UI_SLOT_UPDATED);
        assert_eq!(data["slot_id"], "startup");
        let mut d = self.data();
        d["updates"] = json!(d["updates"].as_u64().unwrap() + 1);
        Box::pin(async { Ok(()) })
    }
}

#[test]
fn failed_sync_resumes_without_repeating_enrollment() {
    let host = Harness::new();
    host.data()["discover_account"] = json!({"status":"ExistingAccount","account_id":"abc"});
    host.data()["services"] = json!([]);
    host.click("discover");
    host.data()["sync_now"] = json!({"ok":false});
    assert_eq!(host.action("sync", Value::Null)["ok"], false);
    let screen = host.render().to_string();
    assert!(screen.contains("Resume sync"));
    assert!(!screen.contains("No changes were made."));
    host.data()["sync_now"] = json!({"ok":true,"hydrated":true});
    host.click("restore");
    host.finished("cloudflare");
    assert_eq!(
        host.data()["calls"],
        json!([
            "discover_account",
            "enroll_existing_account",
            "sync_now",
            "sync_now"
        ])
    );
}
