use super::*;
use crate::host::HostFuture;
use crate::{api, state};
use nacho_contracts::runtime::{RuntimeDeployPlan, RuntimeDeployResource};
use std::future::Future;
use std::sync::Mutex;

#[derive(Default)]
struct TestHost {
    studio: Mutex<Value>,
    log: Mutex<Vec<String>>,
    fail_action: bool,
}

impl Host for TestHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        Box::pin(async move {
            self.log.lock().unwrap().push(format!("{service}.{method}"));
            match (service, method) {
                (services::STORAGE, "kv_get") => Ok(json!({"value": *self.studio.lock().unwrap()})),
                (services::STORAGE, "kv_put") => {
                    *self.studio.lock().unwrap() = input["value"].clone();
                    Ok(Value::Null)
                }
                (services::FS_LOCAL, "list") if input["root"] == "workspace" => {
                    assert_eq!(input["limit"], 0);
                    Ok(json!({"entries":[]}))
                }
                (services::PROJECTS, "add") if !self.fail_action => Ok(json!({
                    "name":"workspace","id":"chosen","root_path":"workspace"
                })),
                (services::PROJECTS, "select") => Ok(Value::Null),
                (services::DEVTOOLS, "get_permissions") => Ok(json!({"scopes":[{
                    "id":"inspect","label":"Inspect","description":"Read settings","enabled":true
                }]})),
                (services::DEVTOOLS, "ui_action") => {
                    assert_eq!(input["service"], services::DEVTOOLS);
                    assert!(
                        self.render()
                            .contains(if input["action_id"] == "toggle_scope" {
                                "Saving…"
                            } else {
                                "Resetting…"
                            })
                    );
                    Ok(json!({"ok":!self.fail_action,"data":null}))
                }
                _ => Err(HostError::new("unavailable", "private diagnostic")),
            }
        })
    }

    fn emit<'a>(&'a self, _: &'a str, _: Value) -> HostFuture<'a, Result<(), HostError>> {
        Box::pin(async { Ok(()) })
    }
}

fn run<F: Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    let std::task::Poll::Ready(result) = future.as_mut().poll(&mut context) else {
        unreachable!()
    };
    result
}

impl TestHost {
    fn tab(&self, tab: &str) {
        let mut studio = self.studio.lock().unwrap();
        studio["active_view"] = json!("settings");
        studio["settings_tab"] = json!(tab);
    }

    fn render(&self) -> String {
        serde_json::to_string(&run(page(self, &run(state::load(self)).unwrap()))).unwrap()
    }

    fn submit(&self, action: &str, payload: Value) -> UiActionRes {
        let req = json!({"action_id":action,"surface_id":"settings","service":SERVICE,"plugin_id":ID,"payload":payload});
        serde_json::from_value(run(api::dispatch(self, SERVICE, "ui_action", req)).unwrap())
            .unwrap()
    }
}

#[test]
fn folder_errors_stay_local_and_keep_the_original_field() {
    let host = TestHost::default();
    host.tab("workspaces");
    let submit = |text| {
        host.submit(
            "submit_workspace_folder",
            json!({"fields":{"workspace_path-0":text}}),
        )
    };
    assert_eq!(submit(" ").data["added"], false);
    assert!(host.render().contains("Enter a folder path"));
    let result = submit("missing");
    assert!(result.ok && result.message.is_none());
    assert_eq!(result.data["added"], false);
    assert!(result.data["error"].is_string());
    let tree = host.render();
    assert!(tree.contains("folder exists"));
    assert!(!tree.contains("private diagnostic"));
    assert_eq!(tree.matches("workspace_path-0").count(), 2);
    assert!(
        !host
            .log
            .lock()
            .unwrap()
            .contains(&format!("{}.add", services::PROJECTS))
    );
    host.tab("appearance");
    assert!(!host.render().contains("folder exists"));
}

#[test]
fn successful_add_clears_prior_errors_and_rekeys_both_controls() {
    let host = TestHost::default();
    host.tab("workspaces");
    let original = json!({"fields":{"workspace_path-0":"missing"}});
    host.submit("submit_workspace_folder", original);
    assert!(host.render().contains("folder exists"));
    let result = host.submit(
        "submit_workspace_folder",
        json!({"field_id":"workspace_path-0","value":"workspace"}),
    );
    assert_eq!(result.data["added"], true);
    assert_eq!(result.data["project_id"], "chosen");
    assert_eq!(host.render().matches("workspace_path-1").count(), 2);
    assert!(!host.render().contains("folder exists"));
    let stale = json!({"fields":{"workspace_path-0":"workspace"}});
    assert!(!host.submit("submit_workspace_folder", stale).ok);
}

#[test]
fn rejected_add_keeps_the_original_field() {
    let host = TestHost {
        fail_action: true,
        ..Default::default()
    };
    host.tab("workspaces");
    let response = host.submit(
        "submit_workspace_folder",
        json!({"fields":{"workspace_path-0":"workspace"}}),
    );
    assert_eq!(response.data["added"], false);
    assert!(response.data["project_id"].is_null());
    let tree = host.render();
    assert!(tree.contains("Couldn’t add this folder"));
    assert_eq!(tree.matches("workspace_path-0").count(), 2);
}

#[test]
fn permission_results_are_scoped_to_the_requested_action() {
    for failed in [false, true] {
        let host = TestHost {
            fail_action: failed,
            ..Default::default()
        };
        host.tab("permissions");
        let result = host.submit("toggle_scope", json!({"scope":"inspect","checked":false}));
        assert_eq!(result.ok, !failed);
        assert!(
            host.render()
                .contains(if failed { "Couldn’t save" } else { "Saved" })
        );
        let reset = host.submit("reset_overrides", Value::Null);
        assert_eq!(reset.ok, !failed);
        assert!(host.render().contains(if failed {
            "Couldn’t reset"
        } else {
            "overrides cleared"
        }));
        host.tab("workspaces");
        assert!(!host.render().contains("overrides"));
    }
}

#[test]
fn builtins_have_independent_scroll_anchors_and_no_unrelated_errors() {
    let host = TestHost::default();
    host.studio.lock().unwrap()["status_banner"] = json!("Invalid repository");
    for (tab, _, _, _) in SECTIONS {
        host.tab(tab);
        let tree = host.render();
        assert!(tree.contains(&format!("settings-scroll-{tab}")));
        assert!(tree.contains("\"size_px\":28"));
        assert!(!tree.contains("Invalid repository"));
    }
    host.tab("removed");
    assert!(host.render().contains("settings-scroll-runtimes"));
}

#[test]
fn review_keeps_every_cost_and_places_cancel_before_and_after_the_table() {
    let mut list = runtime::fallback_list();
    let target = &mut list.runtimes[0];
    target.readiness = nacho_contracts::runtime::RuntimeReadiness::NeedsAuth;
    target.deploy_plan = Some(RuntimeDeployPlan {
        title: "Review".into(),
        summary: "Summary".into(),
        resources: vec![RuntimeDeployResource {
            kind: "Compute".into(),
            name: "A very long name".repeat(8),
            spec: "Long description".repeat(15),
            cost_estimate: "$1,234.5678 per hour plus storage".into(),
        }],
        cost_notes: vec!["Prerequisite".into()],
        confirm_label: "Sign in and deploy".into(),
        confirm_action: "deploy".into(),
        cancel_action: Some("cancel".into()),
    });
    let tree = serde_json::to_string(&runtimes_section(&list)).unwrap();
    let cost = tree.find("$1,234.5678 per hour plus storage").unwrap();
    assert!(tree[..cost].contains("Cancel"));
    assert!(tree[cost..].contains("Cancel"));
    assert!(tree.contains("\"mono\":true"));
    assert!(tree.find("Prerequisite").unwrap() < tree.find("Sign in and deploy").unwrap());
    assert!(!tree.contains("Use as default"));
}

#[test]
fn appearance_uses_an_opaque_label_card_and_checkmark_without_accent_ring() {
    for mode in ["light", "dark"] {
        let studio = StudioState {
            theme_mode: mode.into(),
            ..Default::default()
        };
        let tree = serde_json::to_value(appearance::section(&studio)).unwrap();
        let themes = tree["children"][1]["children"].as_array().unwrap();
        let selected = themes
            .iter()
            .find(|node| node["children"][0]["active"] == true)
            .unwrap();
        assert_eq!(selected["style"]["bg"], Value::Null);
        let choice = &selected["children"][0];
        assert_eq!(choice["payload"]["mode"], mode);
        assert_eq!(choice["style"]["bg"], "card");
        assert!(choice.to_string().contains("\"name\":\"check\""));
        assert!(tree.to_string().contains("Desktop only"));
        assert!(!tree.to_string().contains("reduced_motion"));
    }
}

#[test]
fn removal_restores_a_replaced_builtin_and_drops_the_old_slot() {
    let replacement = ExtraSection {
        id: "optional".into(),
        label: "Optional".into(),
        icon: "settings".into(),
        slot: "settings:optional".into(),
        order: 10,
        replaces: vec!["accounts".into()],
    };
    assert_eq!(
        resolve_tab_with_extras("accounts", &[replacement]),
        "optional"
    );
    assert_eq!(resolve_tab_with_extras("accounts", &[]), "accounts");
    let host = TestHost::default();
    host.tab("optional");
    let tree = host.render();
    assert!(tree.contains("settings-tab-accounts"));
    assert!(!tree.contains("optional"));
}

#[test]
fn agents_tab_keeps_setup_and_provider_banners_at_top() {
    let host = TestHost::default();
    let extra = ExtraSection {
        id: "agents".into(),
        label: "Agents".into(),
        icon: "sparkles".into(),
        slot: "settings:agents".into(),
        order: 1,
        replaces: Vec::new(),
    };
    let runtimes = runtime::fallback_list();
    let projects = projects::ProjectsView {
        projects: Vec::new(),
        active: None,
    };
    for message in [
        "Draft kept. Connect a model, then return to send.",
        "Disconnected provider.",
        "Provider test failed.",
    ] {
        let studio = StudioState {
            active_view: "settings".into(),
            settings_tab: "agents".into(),
            status_banner: Some(message.into()),
            ..Default::default()
        };
        let view = NavView {
            current: "agents",
            studio: &studio,
            runtimes: &runtimes,
            projects: &projects,
            extras: std::slice::from_ref(&extra),
        };
        let pane = run(pane_content(&host, &view));
        let first = serde_json::to_string(&pane[0]).unwrap();
        assert!(first.contains(message));
        if message.starts_with("Draft kept.") {
            assert!(first.contains("Return to draft"));
        }
    }
}
