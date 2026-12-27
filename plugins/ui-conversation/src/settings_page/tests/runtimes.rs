use super::*;
use nacho_contracts::runtime::{RuntimeReadiness, RuntimeTarget};
use std::sync::Mutex;

fn remote() -> RuntimeTarget {
    RuntimeTarget {
        id: "remote".into(),
        label: "Remote".into(),
        service: "service.example".into(),
        plugin_id: "example".into(),
        description: "Remote execution".into(),
        status_detail: Some("Connected".into()),
        disconnect_action: Some("unlink".into()),
        ..runtime::default_target()
    }
}

fn deployed(status: &str) -> RuntimeTarget {
    let mut target = remote();
    target.inventory=Some(serde_json::from_value(json!({
 "runtime_id":"remote","endpoint":"runtime.example","active_instances":2,"standby_instances":1,
 "refresh_action":"reload","sleep_all_action":"sleep","note":"Diagnostic text",
 "resources":[{"name":"Server","kind":"Compute","status":status,"detail":"runtime.example · Diagnostic text"},
 {"name":"Files","kind":"Storage","status":"ready","tone":"success"}]
 })).unwrap());
    target
}

fn section(target: RuntimeTarget) -> Value {
    let mut list = runtime::fallback_list();
    list.runtimes.push(target);
    json!(ready(runtimes_section(&SettingsHost, &list)))
}

fn flat(tree: Value) -> Vec<Value> {
    let mut nodes = vec![];
    flatten(tree, &mut nodes);
    assert_eq!(
        nodes.iter().filter(|n| n["style"]["bg"] == "card").count(),
        1
    );
    assert!(!nodes.iter().any(|n| n["style"]["bg"] == "code"));
    nodes
}

fn check_action(node: &Value, action: &str) {
    assert_eq!(node["action_id"], action);
    assert_eq!(node["service"], "service.example");
    assert_eq!(node["plugin_id"], "example");
    assert!(node["payload"].is_null());
}

#[test]
fn signed_out_has_one_status_per_target_and_no_count() {
    let target = RuntimeTarget {
        readiness: RuntimeReadiness::NeedsAuth,
        status_detail: Some("Sign in required".into()),
        connect_label: Some("Sign in".into()),
        connect_action: Some("login".into()),
        ..remote()
    };
    let nodes = flat(section(target));
    assert_eq!(
        nodes.iter().filter(|n| n["type"] == "status_dot").count(),
        2
    );
    assert!(
        nodes
            .iter()
            .any(|n| n["value"] == "Sign in required" && n["truncate"] == true)
    );
    assert!(!json!(nodes).to_string().contains("Remote execution"));
    assert!(
        nodes
            .iter()
            .any(|n| n["value"] == runtime::default_target().description)
    );
    let button = by_id(&nodes, "runtime-connect-remote");
    check_action(button, "login");
    assert_eq!(button["variant"], "primary");
    let view = NavView {
        mobile: false,
        current: "runtimes",
        studio: &StudioState::default(),
        runtimes: &runtime::fallback_list(),
        projects: &ProjectsView::default(),
        extras: &[],
    };
    assert_eq!(builtin_nav_badge("runtimes", &view), None);
}

#[test]
fn details_hide_diagnostics_and_keep_actions_horizontal() {
    let mut tree = section(deployed("ready"));
    let nodes = flat(tree.clone());
    let details = by_id(&nodes, "runtime-details-remote");
    assert_eq!(details["type"], "collapsible");
    assert_eq!(details["default_open"], false);
    assert_eq!(details["subtitle"], "2 active · 1 standby");
    assert_eq!(tree.to_string().matches("runtime.example").count(), 1);
    assert!(nodes.iter().any(|n| n["value"] == "Diagnostic text"));
    check_action(by_id(&nodes, "runtime-refresh-remote"), "reload");
    check_action(by_id(&nodes, "runtime-sleep-all-remote"), "sleep");
    let rows = tree["children"][1]["children"].as_array_mut().unwrap();
    let actions = &rows[2]["children"][2];
    assert_eq!(actions["style"]["axis"], "horizontal");
    let button = &actions["children"][0];
    assert_eq!(button["action_id"], "set_default_runtime");
    assert_eq!(button["payload"], json!({"runtime_id":"remote"}));
    assert_eq!(rows[3]["children"][0]["id"], "runtime-details-remote");
    rows[3]["children"][0]["children"].take();
    let visible = tree.to_string();
    for hidden in ["runtime.example", "Diagnostic text", "Server", "Disconnect"] {
        assert!(!visible.contains(hidden));
    }
}

#[test]
fn updates_are_summarized_once_and_idle_inventory_is_quiet() {
    for (status, tone) in [("Update available", "warning"), ("Update failed", "danger")] {
        let mut target = deployed(status);
        let inv = target.inventory.as_mut().unwrap();
        inv.active_instances = 0;
        let nodes = flat(section(target.clone()));
        let details = by_id(&nodes, "runtime-details-remote");
        assert_eq!(details["trailing"], status);
        assert!(details["subtitle"].is_null());
        assert!(by_id(&nodes, "runtime-sleep-all-remote").is_null());
        assert!(
            nodes
                .iter()
                .any(|n| n["type"] == "status_dot" && n["tone"] == tone)
        );
        target.status_detail = Some(format!("Connected · {status}"));
        let nodes = flat(section(target));
        assert!(by_id(&nodes, "runtime-details-remote")["trailing"].is_null());
        let text = json!(nodes).to_string();
        assert_eq!(text.matches("Diagnostic text").count(), 1);
        assert!(!text.contains("Remote execution"));
    }
}

#[test]
fn review_folds_notes_and_has_one_footer() {
    let mut target = remote();
    target.deploy_plan=Some(serde_json::from_value(json!({"title":"Review","summary":"Create resources",
 "resources":[{"name":"Files","kind":"Storage","spec":"Small","cost_estimate":"Per use"}],
 "cost_notes":["Usage limits"],"confirm_label":"Deploy","confirm_action":"deploy","cancel_action":"stop"})).unwrap());
    let tree = section(target);
    let nodes = flat(tree.clone());
    assert_eq!(
        by_id(&nodes, "runtime-cost-notes-remote")["default_open"],
        false
    );
    assert_eq!(nodes.iter().filter(|n| n["label"] == "Cancel").count(), 1);
    check_action(by_id(&nodes, "runtime-confirm-deploy-remote"), "deploy");
    check_action(by_id(&nodes, "runtime-cancel-deploy-remote"), "stop");
    let review = &tree["children"][1]["children"][4]["children"];
    assert_eq!(review[2]["style"]["axis"], "horizontal");
    assert_eq!(review[2]["children"][1]["value"], "Per use");
    assert_eq!(review[3]["children"][0]["value"], "Usage limits");
}

#[derive(Default)]
struct Fixture {
    pending: Mutex<Value>,
    calls: Mutex<Vec<Value>>,
}

fn single() -> ListRuntimesRes {
    ListRuntimesRes {
        default_runtime_id: "remote".into(),
        runtimes: vec![remote()],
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
                (services::RUNTIMES, "list") => json!(single()),
                (services::STORAGE, "kv_get") => json!({"value":*self.pending.lock().unwrap()}),
                (services::STORAGE, "kv_put") => {
                    *self.pending.lock().unwrap() = input["value"].clone();
                    Value::Null
                }
                (services::STORAGE, "kv_compare_put") => {
                    let mut pending = self.pending.lock().unwrap();
                    let matches = *pending == input["expected"];
                    if matches {
                        *pending = input["value"].clone();
                    }
                    json!(matches)
                }
                ("service.example", "ui_action") => {
                    self.calls.lock().unwrap().push(input);
                    json!({"ok":true,"data":null})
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
    fn nodes(&self) -> Vec<Value> {
        let mut nodes = vec![];
        flatten(json!(ready(runtimes_section(self, &single()))), &mut nodes);
        nodes
    }
    fn click(&self, button: &Value) -> bool {
        let request = json!({"surface_id":ID,"service":button["service"],"plugin_id":button["plugin_id"],"action_id":button["action_id"],"payload":button["payload"]});
        ready(crate::api::dispatch(self, SERVICE, "ui_action", request)).unwrap()["ok"] == true
    }
}

#[test]
fn single_runtime_disconnect_requires_a_live_confirmation() {
    let host = Fixture::default();
    let nodes = host.nodes();
    assert!(
        !nodes
            .iter()
            .any(|n| n["label"] == "Default" || n["type"] == "collapsible")
    );
    let trigger = by_id(&nodes, "runtime-disconnect-remote");
    assert_eq!(trigger["variant"], "ghost");
    assert!(host.click(trigger));
    let modal = host.nodes();
    let dialog = by_id(&modal, "runtime-disconnect-dialog");
    assert_eq!(dialog["type"], "overlay");
    assert_eq!(dialog["dismiss"]["action_id"], "cancel_runtime_disconnect");
    let confirm = by_id(&modal, "runtime-confirm-disconnect");
    assert_eq!(confirm["variant"], "danger");
    assert!(host.click(by_id(&modal, "runtime-cancel-disconnect")));
    assert!(by_id(&host.nodes(), "runtime-disconnect-dialog").is_null());
    assert!(!host.click(confirm));
    assert!(host.calls.lock().unwrap().is_empty());
    assert!(host.click(trigger));
    assert!(host.click(confirm));
    assert!(!host.click(confirm));
    let calls = host.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    check_action(&calls[0], "unlink");
}

#[test]
fn repeated_resources_have_one_collapsed_summary() {
    let mut target = deployed("active");
    let inv = target.inventory.as_mut().unwrap();
    let mut instance = inv.resources[0].clone();
    instance.status = "sleeping".into();
    for index in 1..25 {
        instance.name = format!("Instance {index}");
        inv.resources.push(instance.clone());
    }
    let mut tree = section(target);
    let children = tree["children"][1]["children"][3]["children"][0]["children"][0]["children"]
        .as_array_mut()
        .unwrap();
    let groups = children
        .iter()
        .filter(|node| node["type"] == "collapsible")
        .count();
    assert_eq!(groups, 1);
    let group = children
        .iter_mut()
        .find(|node| node["type"] == "collapsible")
        .unwrap();
    assert_eq!(group["title"], "25 Compute");
    assert_eq!(group["subtitle"], "1 active · 24 sleeping");
    assert_eq!(group["default_open"], false);
    let contents = group["children"].take().to_string();
    assert!(contents.contains("Instance 24"));
    assert!(!tree.to_string().contains("Instance "));
}
