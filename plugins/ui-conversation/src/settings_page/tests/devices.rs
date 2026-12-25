use super::*;
use std::sync::{
    Mutex,
    atomic::{AtomicUsize, Ordering::Relaxed},
};

struct Fixture {
    account: Value,
    entry: Value,
    capabilities: Value,
    error: bool,
    cache: Mutex<Value>,
    rows: Mutex<Value>,
    fetches: AtomicUsize,
    revokes: AtomicUsize,
    ignore_revoke: bool,
}

impl Default for Fixture {
    fn default() -> Self {
        Self {
            account: json!({"id":"space","service":"service.example","plugin_id":"example",
                "status":"signed_in","icon":"cloud","label":"Workspace","identity":"Pat"}),
            entry: json!({"slot":"onboarding:entry","service":"service.example","plugin_id":"example",
                "metadata":{"runtime_id":"space","capabilities":["device_pairing"]}}),
            capabilities: json!({"ephemeral_image":true}),
            error: false,
            cache: Mutex::default(),
            rows: Mutex::new(json!({"current_device_id":"dev_self","devices":[
                {"device_id":"dev_self","name":"Computer","current":true,"device_token":"must_not_leak"},
                {"device_id":"dev_phone","name":"Phone","created_at_ms":60000,"last_seen_ms":120000,"current":false},
                {"device_id":"dev_gone","name":"Revoked","current":false,"revoked_at_ms":300000}
            ]})),
            fetches: AtomicUsize::default(),
            revokes: AtomicUsize::default(),
            ignore_revoke: false,
        }
    }
}

impl Host for Fixture {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        Box::pin(async move {
            Ok(match (service, method) {
                ("service.ui.shell", "list_extensions") => json!({"slot_providers":[self.entry]}),
                (services::ACCOUNTS, "list") => {
                    json!({"primary_id":"space","accounts":[self.account]})
                }
                (services::STORAGE, "kv_get") => match input["key"].as_str() {
                    Some("studio") => {
                        json!({"value":{"active_view":"settings","settings_tab":"devices"}})
                    }
                    Some("capabilities") => json!({"value":self.capabilities}),
                    Some("device_list") => json!({"value":*self.cache.lock().unwrap()}),
                    _ => json!({}),
                },
                (services::STORAGE, "kv_compare_put") => {
                    assert_eq!(input["ephemeral"], true);
                    assert!(!input.to_string().contains("must_not_leak"));
                    let mut cache = self.cache.lock().unwrap();
                    assert_eq!(*cache, input["expected"]);
                    *cache = input["value"].clone();
                    json!(true)
                }
                ("service.example", "list_devices") => {
                    self.fetches.fetch_add(1, Relaxed);
                    if self.error {
                        return Err(HostError::new("offline", "must_not_leak"));
                    }
                    self.rows.lock().unwrap().clone()
                }
                ("service.example", "revoke_device") => {
                    assert_eq!(
                        input,
                        json!({"current_device_id":"dev_self","device_id":"dev_phone"})
                    );
                    self.revokes.fetch_add(1, Relaxed);
                    if !self.ignore_revoke {
                        self.rows.lock().unwrap()["devices"][1]["revoked_at_ms"] = json!(1000);
                    }
                    json!({"ok":true})
                }
                _ => return Err(HostError::new("unsupported", method)),
            })
        })
    }

    fn emit<'a>(&'a self, _: &'a str, _: Value) -> HostFuture<'a, Result<(), HostError>> {
        Box::pin(async { Ok(()) })
    }
}

impl Fixture {
    fn render(&self) -> Vec<Value> {
        let client = UiClientContext {
            form_factor: UiFormFactor::Desktop,
            ..Default::default()
        };
        let studio = StudioState {
            settings_tab: "devices".into(),
            ..Default::default()
        };
        let tree = ready(page(self, &studio, Some(&client)));
        let mut nodes = Vec::new();
        flatten(json!(tree), &mut nodes);
        nodes
    }

    fn action(&self, action: &str, id: &str) -> Value {
        let request = json!({"service":SERVICE, "plugin_id":ID,"surface_id":"test","action_id":action,
            "client_context":{"form_factor":"desktop"},
            "payload":{"device_id":id,"current_device_id":"dev_self","service":"untrusted"}});
        ready(crate::api::dispatch(self, SERVICE, "ui_action", request)).unwrap()
    }
}

#[test]
fn only_current_workspace_and_desktop_can_show_the_action() {
    let mut host = Fixture::default();
    let nodes = host.render();
    assert_eq!(by_id(&nodes, "settings-tab-devices")["active"], true);
    let button = by_id(&nodes, "devices-pair");
    assert_eq!(button["service"], "service.example");
    assert_eq!(button["action_id"], "show_pairing_qr");
    assert_eq!(button["payload"]["current_device_id"], "dev_self");
    let text = json!(nodes).to_string();
    for expected in [
        "This desktop",
        "dev_phone",
        "Last seen 1970-01-01 00:02 UTC",
        "Enrolled 1970-01-01 00:01 UTC",
    ] {
        assert!(text.contains(expected));
    }
    for excluded in [
        "dev_gone",
        "devices-revoke-dev_self",
        "must_not_leak",
        "data_base64",
        "nonce",
    ] {
        assert!(!text.contains(excluded));
    }
    host.capabilities = Value::Null;
    assert!(by_id(&host.render(), "devices-pair").is_null());
    host.capabilities = json!({"ephemeral_image":true});
    host.account["status"] = json!("signed_out");
    assert!(by_id(&host.render(), "devices-pair").is_null());
    host.account["status"] = json!("signed_in");
    host.entry["service"] = json!("untrusted");
    assert!(by_id(&host.render(), "devices-pair").is_null());
    assert_eq!(host.fetches.load(Relaxed), 1);
    let mobile = render("devices", UiViewport::Compact, UiFormFactor::Mobile);
    assert!(by_id(&mobile, "devices-pair").is_null());
}

#[test]
fn confirmation_is_scoped_one_shot_and_verified() {
    let host = Fixture::default();
    host.render();
    for id in ["dev_self", "dev_gone", "missing"] {
        assert_eq!(host.action("request_device_revoke", id)["ok"], false);
    }
    let act = |action| host.action(action, "dev_phone")["ok"] == true;
    assert!(!act("confirm_device_revoke"));
    assert!(act("request_device_revoke"));
    assert!(!by_id(&host.render(), "devices-revoke-confirm").is_null());
    assert!(act("cancel_device_revoke"));
    assert!(!act("confirm_device_revoke"));
    assert!(act("request_device_revoke"));
    assert_eq!(host.fetches.load(Relaxed), 1);
    assert!(act("confirm_device_revoke"));
    assert_eq!(host.fetches.load(Relaxed), 2);
    assert!(!act("confirm_device_revoke"));
    assert_eq!(host.revokes.load(Relaxed), 1);
    assert!(by_id(&host.render(), "devices-revoke-dev_phone").is_null());
}

#[test]
fn retry_and_unverified_revocation_dont_report_success() {
    let mut host = Fixture {
        error: true,
        ignore_revoke: true,
        ..Default::default()
    };
    let nodes = host.render();
    assert!(by_id(&nodes, "devices-pair").is_null());
    assert!(!json!(nodes).to_string().contains("must_not_leak"));
    host.error = false;
    assert_eq!(host.action("refresh_devices", "")["ok"], true);
    assert_eq!(
        host.action("request_device_revoke", "dev_phone")["ok"],
        true
    );
    assert_eq!(
        host.action("confirm_device_revoke", "dev_phone")["ok"],
        false
    );
    assert!(!by_id(&host.render(), "devices-revoke-dev_phone").is_null());
}
