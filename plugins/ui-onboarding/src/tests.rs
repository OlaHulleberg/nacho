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
fn gate_rechecks_storage_sessions_registries_and_contributors() {
    for (key, value) in [
        ("fresh", json!(false)),
        ("accounts", json!([{"status":"signed_in","identity":"octocat"}])),
        ("providers", json!([{"key_source":"environment"}])),
        ("providers", json!([{"key_source":"env"}])),
    ] {
        let host = Harness::new();
        host.data()[key] = value;
        assert!(!host.render().is_null(), "{key} should keep onboarding visible");
    }
    for (key, value) in [
        ("kv", json!({"done":true})),
        ("sessions", json!([{"archived":true}])),
        ("sessions", json!([{"archived":false}])),
        ("providers", json!([{"key_source":"stored"}])),
        ("providers", json!([{"key_source":"missing","base_url_override":"https://api.example"}])),
        ("providers", json!([{"key_source":"missing","masked_key":"sk-..."}])),
        ("providers_ready", json!(true)),
        ("runtimes", json!([{"id":"remote","readiness":"ready"}])),
        ("runtimes", json!([{"id":"remote","readiness":"needs_auth","inventory":{"account":"Ada"}}])),
        ("slots", json!([])),
    ] {
        let host = Harness::new();
        assert!(!host.render().is_null());
        host.data()[key] = value;
        assert!(host.render().is_null(), "{key}");
    }
}

#[test]
fn welcome_follows_theme_and_skip_enters_local_workspace() {
    let host = Harness::new();
    assert!(
        host.render()
            .to_string()
            .contains(include_str!("../art/welcome-night.png.b64"))
    );
    host.data()["theme"] = json!("light");
    assert!(
        host.render()
            .to_string()
            .contains(include_str!("../art/welcome-day.png.b64"))
    );
    host.click("local");
    host.finished("local");
    assert_eq!(host.data()["calls"], json!([]));
}

#[test]
fn returning_account_restores_then_skips_configured_steps() {
    let host = Harness::new();
    host.data()["discover_account"] = json!({"status":"ExistingAccount","account_id":"abc","account":"Ada",
        "summary":{"thread_count":7,"boat_ready":true,"signed_in_harnesses":["abc"],"plugin_count":5}});
    host.click("discover");
    let screen = host.render().to_string();
    assert!(screen.contains("7 threads · Boat.dev connected · 1 agent · 5 plugins"));
    host.data()["sessions"] = json!([{}]);
    host.click("sync");
    host.finished("cloudflare");
    assert_eq!(
        host.data()["calls"],
        json!(["discover_account", "enroll_existing_account", "sync_now"])
    );
    assert!(
        host.data()["progress"]
            .to_string()
            .contains("Enrolling this device")
    );
}

#[test]
fn new_account_deploys_then_connects_compute_and_finishes() {
    let host = Harness::new();
    host.click("discover");
    assert!(host.render().to_string().contains("Deploy to Cloudflare"));
    host.click("deploy");
    assert_eq!(host.data()["default"], "cloudflare");
    assert_eq!(host.data()["last_input"]["account_id"], "abc");
    assert!(host.render().to_string().contains("Boat.dev API key"));
    assert!(host.render().to_string().contains(r#""masked":true"#));
    host.click("cli");
    host.click("connect");
    assert_eq!(host.data()["last_input"]["use_cli"], true);
    assert!(host.render().to_string().contains("Connected ✓"));
    host.click("next");
    assert!(host.render().to_string().contains("Test agent"));
    host.click("back");
    host.click("next");
    host.click("finish");
    host.finished("cloudflare");
}

#[test]
fn retry_only_rediscovers_and_local_remains_available() {
    let host = Harness::new();
    host.data()["discover_account"] =
        json!({"status":"Error","kind":"permission","message":"Access denied"});
    host.click("discover");
    let screen = host.render().to_string();
    assert!(screen.contains("No changes were made."));
    assert!(screen.contains("Permission required"));
    host.click("discover");
    assert_eq!(host.action("deploy", Value::Null)["ok"], false);
    assert_eq!(
        host.data()["calls"],
        json!(["discover_account", "discover_account"])
    );
    host.click("local");
    host.finished("local");
}

#[test]
fn obsolete_saved_step_returns_to_welcome() {
    let host = Harness::new();
    host.click("discover");
    host.data()["kv"]["flow"]["page"] = json!("RemovedStep");
    assert!(host.render().to_string().contains("Welcome to"));
    host.click("discover");
    assert!(host.render().to_string().contains("Deploy to Cloudflare"));
}

#[test]
fn optional_contributors_can_disappear_at_any_step() {
    let host = Harness::new();
    host.click("discover");
    host.data()["slots"].as_array_mut().unwrap().remove(1);
    host.click("deploy");
    assert!(host.render().to_string().contains("Test agent"));
    host.data()["slots"].as_array_mut().unwrap().pop();
    host.click("finish");
    host.finished("cloudflare");
    let host = Harness::new();
    host.data()["services"] = json!([]);
    host.click("discover");
    host.click("deploy");
    host.finished("cloudflare");
    let host = Harness::new();
    host.click("discover");
    host.data()["slots"].as_array_mut().unwrap().remove(0);
    assert!(host.render().is_null());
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

#[test]
fn failed_compute_can_be_skipped_without_keeping_the_key() {
    let host = Harness::new();
    host.click("discover");
    host.click("deploy");
    host.data()["connect_worker"] = json!({"connected":false});
    let response = host.action("connect", json!({"fields":{"compute_key":"test-key"}}));
    assert_eq!(response["ok"], false);
    assert_eq!(host.data()["last_input"]["api_key"], "test-key");
    assert!(!host.data()["kv"].to_string().contains("test-key"));
    assert!(!host.render().to_string().contains("Connected ✓"));
    host.click("next");
    host.click("finish");
    host.finished("cloudflare");
}

#[test]
fn stale_enrollment_progress_is_ignored_on_render_and_retry() {
    let host = Harness::new();
    host.data()["kv"]["flow"] = json!({
        "page":"Existing","entry":"sync","account":{"account_id":"abc"},
        "progress":"Enrolling this device...","use_cli":false
    });
    let screen = host.render().to_string();
    assert!(screen.contains("Sync & Continue"));
    assert!(!screen.contains("Enrolling this device"));
    host.click("sync");
    assert!(host.render().to_string().contains("Boat.dev API key"));
    assert!(host.data()["kv"]["flow"].get("progress").is_none());
}

#[test]
fn interrupted_restore_checkpoint_is_immediately_retryable() {
    let host = Harness::new();
    let state = crate::state::State {
        page: crate::state::Page::Restore,
        entry: Some("sync".into()),
        progress: Some("Restoring settings".into()),
        ..Default::default()
    };
    block_on(state.save(&host)).unwrap();
    assert!(host.render().to_string().contains("Restoring settings"));
    assert_eq!(host.action("restore", Value::Null)["ok"], false);
    let restarted = Harness::new();
    restarted.data()["kv"] = host.data()["kv"].clone();
    assert!(restarted.render().to_string().contains("Resume sync"));
    restarted.click("restore");
    assert_eq!(restarted.data()["calls"], json!(["sync_now"]));
}

#[test]
fn hydrated_enrollment_skips_redundant_sync_now_call() {
    let host = Harness::new();
    host.data()["discover_account"] =
        json!({"status":"ExistingAccount","account_id":"abc","account":"Ada"});
    host.data()["enroll_existing_account"] = json!({
        "ok": true,
        "sync": {
            "ok": true,
            "hydrated": true,
            "summary": {"boat_ready": true, "signed_in_harnesses": ["claude"]}
        }
    });
    host.click("discover");
    host.click("sync");
    host.finished("cloudflare");
    assert_eq!(
        host.data()["calls"],
        json!(["discover_account", "enroll_existing_account"])
    );
}
