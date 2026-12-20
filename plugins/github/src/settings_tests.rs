#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::api;
use crate::host::{Host, HostError, HostFuture};
use crate::test_runtime::{Runtime, runtimes};
use nacho_contracts::services;
use serde_json::{Value, json};

#[derive(Default)]
struct SettingsHost {
    runtime: Runtime,
    cloud: bool,
    shell_fail: bool,
    decisions: Vec<Value>,
}

impl SettingsHost {
    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match (service, method) {
            (services::DECISIONS, "list") => Ok(json!({"decisions":self.decisions})),
            (services::RUNTIMES, "list") if !self.cloud => Ok(runtimes()),
            (services::SHELL_LOCAL, "run") => Ok(if self.shell_fail {
                json!({"stdout": "", "stderr": "not logged in", "exit_code": 1})
            } else {
                json!({"stdout": "ghp_cli_secret\n", "stderr": "", "exit_code": 0})
            }),
            ("test.runtime", "integration_settings") if !self.cloud => {
                self.runtime.call(input, |_| unreachable!())
            }
            (services::GITHUB_AUTHORITY, _) if self.cloud => {
                let action = match method {
                    "account_status" => "status".to_owned(),
                    other => other.replace('_', "-"),
                };
                let req = json!({"integration":"github","action":action,"payload":input});
                let res = self.runtime.call(req, |_| unreachable!())?;
                if res["ok"] == false {
                    return Err(HostError::new("conflict", "GitHub settings changed."));
                }
                Ok(res["data"].clone())
            }
            _ => Err(HostError::new("service_not_found", service)),
        }
    }

    async fn render(&self) -> Value {
        api::dispatch(self, services::GITHUB, "render_ui", json!({}))
            .await
            .unwrap()["root"]
            .clone()
    }

    async fn submit(&self, control: &Value) -> Value {
        let mut payload = control["payload"].clone();
        if control["action_id"] == "cloud_connect" {
            assert_eq!(control["field_ids"], json!(["github-cloud-token"]));
            payload["fields"][control["field_ids"][0].as_str().unwrap()] = json!("ghp_test_secret");
        }
        if control["action_id"] == "cloud_set_coauthor_commits" {
            payload["checked"] = json!(!payload["coauthor_commits"].as_bool().unwrap_or(true));
        }
        if control["action_id"] == "cloud_set_git_identity" {
            assert_eq!(
                control["field_ids"],
                json!(["github-git-name", "github-git-email"])
            );
            payload["fields"] = json!({
                "github-git-name": "Custom Name",
                "github-git-email": "custom@example.com"
            });
        }
        let req = json!({"surface_id":"github","plugin_id":"nacho.github","service":services::GITHUB,
            "action_id":control["action_id"],"payload":payload});
        let result = api::dispatch(self, services::GITHUB, "ui_action", req)
            .await
            .unwrap();
        assert!(!result.to_string().contains("ghp_test_secret"));
        result
    }
}

impl Host for SettingsHost {
    fn cloud(&self) -> bool {
        self.cloud
    }
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        Box::pin(std::future::ready(self.handle(service, method, input)))
    }
    fn emit<'a>(&'a self, _: &'a str, _: Value) -> HostFuture<'a, Result<(), HostError>> {
        Box::pin(std::future::ready(Ok(())))
    }
}

fn find<'a>(root: &'a Value, id: &str) -> Option<&'a Value> {
    if root["id"] == id || root["field_id"] == id {
        return Some(root);
    }
    ["children", "items"]
        .into_iter()
        .filter_map(|key| root[key].as_array())
        .flatten()
        .find_map(|node| find(node, id))
}

fn control<'a>(root: &'a Value, id: &str) -> &'a Value {
    find(root, id).unwrap_or_else(|| unreachable!("missing {id}"))
}

#[tokio::test]
async fn single_account_lifecycle_on_both_hosts() {
    for cloud in [false, true] {
        let host = SettingsHost {
            cloud,
            ..Default::default()
        };
        let page = host.render().await;
        let text = page.to_string();
        for absent in [
            "Local ",
            "Cloud ",
            "Fingerprint",
            "api.github.com",
            "GitHub App",
            "Review in For you.",
        ] {
            assert!(!text.contains(absent), "{absent}");
        }
        if cloud {
            assert!(!text.contains("Use gh CLI"));
        } else {
            assert!(text.contains("Use gh CLI"));
        }
        assert_eq!(text.matches("Connected as octocat").count(), 1);
        assert!(text.contains("All repositories use your default access."));
        let manage = control(&page, "github-manage");
        assert_eq!(manage["default_open"], false);
        assert_eq!(control(manage, "github-cloud-token")["masked"], true);
        let replace = control(manage, "github-cloud-connect");
        assert_eq!(replace["label"], "Save token");
        assert_eq!(host.submit(replace).await["ok"], true);
        let stale = host
            .submit(control(manage, "github-cloud-disconnect"))
            .await;
        assert_eq!(stale["ok"], false);
        assert!(stale["message"].as_str().unwrap().contains("changed"));
        let page = host.render().await;
        assert_eq!(
            host.submit(control(&page, "github-cloud-disconnect")).await["ok"],
            true
        );
        host.runtime.0.lock().unwrap()["warning"] = json!("Disconnected warning");
        let page = host.render().await;
        assert!(!page.to_string().contains("Disconnected warning"));
        assert!(find(&page, "github-manage").is_none());
        assert_eq!(control(&page, "github-cloud-token")["masked"], true);
        let connect = control(&page, "github-cloud-connect");
        assert_eq!(connect["label"], "Connect with token");
        assert_eq!(host.submit(connect).await["ok"], true);
        let page = host.render().await;
        let reset = control(&page, "github-cloud-reset");
        assert_eq!(reset["variant"], "danger");
        assert_eq!(host.submit(reset).await["ok"], true);
        assert!(host.render().await.to_string().contains("Connect GitHub"));
    }
}

#[tokio::test]
async fn policy_copy_and_clear_match_the_saved_default() {
    for cloud in [false, true] {
        let host = SettingsHost {
            cloud,
            ..Default::default()
        };
        for (policy, description) in [
            (
                "read_only",
                "Nacho can read repositories without making changes.",
            ),
            (
                "ask",
                "Nacho asks before writing unless a rule or approval allows it.",
            ),
            (
                "full_access",
                "Nacho can write without asking by default. Rules can still restrict access or branches.",
            ),
        ] {
            let page = host.render().await;
            let item = control(&page, &format!("github-cloud-policy-{policy}"));
            assert_eq!(host.submit(item).await["ok"], true);
            assert_eq!(host.submit(item).await["ok"], false);
            let page = host.render().await;
            assert!(page.to_string().contains(description));
            let clear = control(&page, "github-cloud-clear-threads");
            assert_eq!(clear["payload"]["policy"], policy);
            assert_eq!(host.submit(clear).await["ok"], true);
            assert_eq!(host.submit(clear).await["ok"], false);
            assert!(host.render().await.to_string().contains(description));
        }
    }
}

#[tokio::test]
async fn counted_decisions_include_only_pending_github_requests() {
    let mut host = SettingsHost::default();
    for (id, plugin, status) in [
        ("local", "nacho.github", "pending"),
        ("projected", "nacho.github", "pending"),
        ("resolved", "nacho.github", "resolved"),
        ("other", "other", "pending"),
    ] {
        host.decisions.push(json!({"id":id,"status":status,"request":{
            "session_id":id,"plugin_id":plugin,"title":"Approval","kind":{"kind":"approval","actions":[]}
        }}));
    }
    assert!(
        host.render()
            .await
            .to_string()
            .contains("2 requests need your approval")
    );
    host.decisions.remove(0);
    assert!(
        host.render()
            .await
            .to_string()
            .contains("1 request needs your approval")
    );
    host.decisions.remove(0);
    assert!(
        !host
            .render()
            .await
            .to_string()
            .contains("Review in For you.")
    );
}

#[tokio::test]
async fn gh_cli_button_imports_the_local_login_into_the_cloud_account() {
    let host = SettingsHost::default();
    host.runtime.0.lock().unwrap()["connected"] = json!(false);
    let page = host.render().await;
    let button = control(&page, "github-cloud-gh-cli");
    assert_eq!(button["action_id"], "cloud_connect_gh_cli");
    assert_eq!(button["icon"], "terminal");
    assert_eq!(button["label"], "Continue with gh CLI");
    assert_eq!(button["variant"], "secondary");
    assert_eq!(control(&page, "github-device-start")["variant"], "primary");
    let result = host.submit(button).await;
    assert_eq!(result["ok"], true, "{result}");
    assert!(!result.to_string().contains("ghp_cli_secret"));
    assert_eq!(host.runtime.0.lock().unwrap()["connected"], true);

    let cloud = SettingsHost {
        cloud: true,
        ..Default::default()
    };
    cloud.runtime.0.lock().unwrap()["connected"] = json!(false);
    let page = cloud.render().await;
    assert!(find(&page, "github-cloud-gh-cli").is_none());
    let result = cloud
        .submit(&json!({
            "action_id": "cloud_connect_gh_cli",
            "payload": {"expected_generation": 3, "expected_policy_revision": 7}
        }))
        .await;
    assert_eq!(result["ok"], false);
}

#[tokio::test]
async fn device_flow_is_primary_and_detected_gh_cli_is_secondary() {
    let host = SettingsHost::default();
    host.runtime.0.lock().unwrap()["connected"] = json!(false);
    let page = host.render().await;
    let start = control(&page, "github-device-start");
    assert_eq!(start["label"], "Connect with GitHub");
    assert_eq!(start["variant"], "primary");
    assert_eq!(start["action_id"], "cloud_device_start");
    let gh = control(&page, "github-cloud-gh-cli");
    assert_eq!(gh["label"], "Continue with gh CLI");
    assert_eq!(gh["variant"], "secondary");
    let text = page.to_string();
    assert!(text.contains("Use your GitHub account"));
    assert!(text.contains("Or use your local GitHub CLI login."));
    assert!(text.contains("Use a personal access token"));
    assert!(text.contains("Stored only in your own Nacho deployment"));
    assert!(text.contains("never on central Nacho infrastructure"));
    assert!(text.contains("Only you can access it."));

    let missing = SettingsHost {
        shell_fail: true,
        ..Default::default()
    };
    missing.runtime.0.lock().unwrap()["connected"] = json!(false);
    let page = missing.render().await;
    assert!(find(&page, "github-cloud-gh-cli").is_none());
    assert_eq!(control(&page, "github-device-start")["variant"], "primary");
    assert_eq!(control(&page, "github-cloud-connect")["variant"], "secondary");
}

#[tokio::test]
async fn device_flow_shows_code_and_connects_the_cloud_account() {
    let host = SettingsHost::default();
    host.runtime.0.lock().unwrap()["connected"] = json!(false);
    let page = host.render().await;
    let start = host.submit(control(&page, "github-device-start")).await;
    assert_eq!(start["ok"], true, "{start}");
    let page = host.render().await;
    let text = page.to_string();
    assert!(text.contains("ABCD-1234"));
    assert!(text.contains("https://github.com/login/device"));
    assert!(text.contains("stored only in your own Nacho deployment"));
    assert_eq!(control(&page, "github-device-check")["action_id"], "cloud_device_poll");
    assert_eq!(control(&page, "github-device-copy")["service"], "client.clipboard");
    assert_eq!(control(&page, "github-device-open")["action_id"], "cloud_device_open");

    let cancelled = host.submit(control(&page, "github-device-cancel")).await;
    assert_eq!(cancelled["ok"], true, "{cancelled}");
    let page = host.render().await;
    assert!(!page.to_string().contains("ABCD-1234"));
    assert!(find(&page, "github-device-start").is_some());

    let started = host.submit(control(&page, "github-device-start")).await;
    assert_eq!(started["ok"], true, "{started}");
    let page = host.render().await;
    let connected = host.submit(control(&page, "github-device-check")).await;
    assert_eq!(connected["ok"], true, "{connected}");
    let page = host.render().await;
    let text = page.to_string();
    assert!(text.contains("Connected as octocat"));
    assert!(text.contains("https://github.com/apps/nacho-harness-cloud/installations/new"));
    assert!(find(&page, "github-cloud-check-installation").is_some());

    let cloud = SettingsHost {
        cloud: true,
        ..Default::default()
    };
    cloud.runtime.0.lock().unwrap()["connected"] = json!(false);
    let page = cloud.render().await;
    let started = cloud.submit(control(&page, "github-device-start")).await;
    assert_eq!(started["ok"], true, "{started}");
    let page = cloud.render().await;
    assert!(find(&page, "github-device-open").is_none());
    assert!(page.to_string().contains("https://github.com/login/device"));
}


#[tokio::test]
async fn git_identity_settings_save_and_reset() {
    for cloud in [false, true] {
        let host = SettingsHost {
            cloud,
            ..Default::default()
        };
        let page = host.render().await;
        assert_eq!(
            control(&page, "github-git-name")["placeholder"],
            "Default: Octo Cat"
        );
        assert_eq!(
            control(&page, "github-git-email")["placeholder"],
            "Default: octocat@users.noreply.github.com"
        );
        assert!(find(&page, "github-git-identity-reset").is_none());
        let saved = host.submit(control(&page, "github-git-identity-save")).await;
        assert_eq!(saved["ok"], true, "{saved}");
        assert_eq!(saved["data"]["git_identity"]["name"], "Custom Name");
        assert_eq!(saved["data"]["git_identity"]["email"], "custom@example.com");
        assert_eq!(saved["data"]["git_name_override"], "Custom Name");
        let page = host.render().await;
        assert_eq!(control(&page, "github-git-name")["value"], "Custom Name");
        assert_eq!(control(&page, "github-git-email")["value"], "custom@example.com");
        assert!(find(&page, "github-git-identity-reset").is_some());
        let reset = host
            .submit(control(&page, "github-git-identity-reset"))
            .await;
        assert_eq!(reset["ok"], true, "{reset}");
        assert!(reset["data"]["git_name_override"].is_null());
        let page = host.render().await;
        assert_eq!(control(&page, "github-git-name")["value"], "");
        assert!(find(&page, "github-git-identity-reset").is_none());
    }
}

#[tokio::test]
async fn coauthor_toggle_is_on_by_default_and_persists() {
    for cloud in [false, true] {
        let host = SettingsHost {
            cloud,
            ..Default::default()
        };
        let page = host.render().await;
        let toggle = control(&page, "github-coauthor-commits");
        assert_eq!(toggle["type"], "toggle_switch");
        assert_eq!(toggle["checked"], true);
        assert_eq!(toggle["action_id"], "cloud_set_coauthor_commits");
        let saved = host.submit(toggle).await;
        assert_eq!(saved["ok"], true, "{saved}");
        assert_eq!(saved["data"]["coauthor_commits"], false);
        let page = host.render().await;
        assert_eq!(control(&page, "github-coauthor-commits")["checked"], false);
        let saved = host.submit(control(&page, "github-coauthor-commits")).await;
        assert_eq!(saved["ok"], true, "{saved}");
        assert_eq!(saved["data"]["coauthor_commits"], true);
    }
}
