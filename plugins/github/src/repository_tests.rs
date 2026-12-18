use super::*;

fn issue(host: &ApprovalHost, session: &str) -> InvokeToolRes {
    host.invoke(
        session,
        "github_create_issue",
        json!({"owner":"octocat","repo":"demo","title":session}),
    )
}

#[test]
fn thread_grant_covers_root_subagents_and_push_but_not_forks_or_direct_writes() {
    let host = ApprovalHost::configured_ask();
    let pending = pending_request_id(&issue(&host, "child"));
    assert_eq!(host.resolve(&pending, "always_accept_thread")["ok"], true);
    assert_eq!(host.write_state()["write_policy"], "ask");
    assert!(issue(&host, "s1").ok);
    assert!(issue(&host, "child").ok);
    *host.project.lock().unwrap() = Some(demo_project());
    assert!(host.invoke("s1", "github_push", json!({})).ok);
    assert_eq!(host.push_calls.lock().unwrap().len(), 1);
    assert!(issue(&host, "s2").pending.is_some());
    assert!(issue(&host, "fork").pending.is_some());
    let direct = run(api::dispatch(
        &host,
        services::GITHUB,
        "put_file",
        put_file_args(),
    ))
    .unwrap_err();
    assert_eq!(direct.code, "approval_required");
    assert_eq!(
        host.ui_action(
            "cloud_clear_thread_grants",
            json!({"policy":"ask","expected_generation":3,"expected_policy_revision":8})
        )["ok"],
        true
    );
    assert!(issue(&host, "s1").pending.is_some());
}

#[test]
fn thread_grants_expire_on_reset_policy_change_and_reconnecting_same_account() {
    for action in ["reset_write_grants", "set_write_policy", "reconnect"] {
        let host = ApprovalHost::configured_ask();
        let pending = pending_request_id(&issue(&host, "s1"));
        assert_eq!(host.resolve(&pending, "always_accept_thread")["ok"], true);
        assert!(issue(&host, "s1").ok);
        if action == "reconnect" {
            host.replace_token("ghp_write");
        } else {
            assert_eq!(host.ui_action(action, json!({"policy":"ask"}))["ok"], true);
        }
        assert!(issue(&host, "s1").pending.is_some());
    }
}

fn find_button(node: &Value, action: &str, access: &str, repo: Option<&str>) -> Option<Value> {
    if node["type"] == "action_button"
        && node["action_id"] == action
        && node["payload"]["repository"].as_str() == repo
        && node["payload"]["access"].as_str().unwrap_or_default() == access
    {
        return Some(node.clone());
    }
    node["children"]
        .as_array()?
        .iter()
        .find_map(|n| find_button(n, action, access, repo))
}

fn form(root: &Value, access: &str, repo: Option<&str>) -> Value {
    let verb = if access.is_empty() { "delete" } else { "set" };
    let action = format!("cloud_{verb}_repo_policy");
    let button = find_button(root, &action, access, repo).expect("repository action");
    let mut payload = button["payload"].clone();
    if let Some(fields) = button["field_ids"].as_array() {
        for id in fields.iter().filter_map(Value::as_str) {
            payload["fields"][id] = if id.ends_with("-repository") {
                json!("Octocat/Demo")
            } else if id.ends_with("-protected") {
                json!("main, release")
            } else {
                json!("feat, fix/")
            };
        }
    }
    json!({"surface_id":button["id"],"plugin_id":"nacho.github","service":services::GITHUB,"action_id":action,"payload":payload})
}

fn desktop_form(host: &ApprovalHost, access: &str, repo: Option<&str>) -> Value {
    form(&host.render("settings:github")["root"], access, repo)
}

fn submit(host: &ApprovalHost, req: &Value) -> Value {
    run(api::dispatch(
        host,
        services::GITHUB,
        "ui_action",
        req.clone(),
    ))
    .unwrap()
}

#[test]
fn repository_editor_adds_edits_deletes_and_preserves_default() {
    let host = ApprovalHost::configured_ask();
    let new = desktop_form(&host, "full_access", None);
    let saved = submit(&host, &new);
    assert_eq!(saved["ok"], true, "{saved}");
    assert_eq!(submit(&host, &new)["ok"], false);
    assert_eq!(host.write_state()["write_policy"], "ask");
    verify_repo_scope(&host);
    let repo = Some("Octocat/Demo");
    let edit = desktop_form(&host, "ask", repo);
    assert_eq!(submit(&host, &edit)["ok"], true);
    assert!(issue(&host, "s2").pending.is_some());
    let pending = pending_request_id(&issue(&host, "s1"));
    let readonly = desktop_form(&host, "read_only", repo);
    assert_eq!(submit(&host, &readonly)["ok"], true);
    assert_eq!(host.resolve(&pending, "always_accept_thread")["ok"], false);
    let err = host.invoke_err("s1", "github_put_file", put_file_args());
    assert_eq!(err.code, "github_read_only");
    let delete = desktop_form(&host, "", repo);
    assert_eq!(submit(&host, &delete)["ok"], true);
    assert!(issue(&host, "s1").pending.is_some());
    assert!(
        !host
            .render("settings:github")
            .to_string()
            .contains("Octocat/Demo")
    );
}

#[test]
fn branch_rules_apply_before_thread_grants_and_to_direct_writes() {
    let host = ApprovalHost::configured_ask();
    let new = desktop_form(&host, "ask", None);
    assert_eq!(submit(&host, &new)["ok"], true);
    let pending = pending_request_id(&issue(&host, "s1"));
    assert_eq!(host.resolve(&pending, "always_accept_thread")["ok"], true);
    for (branch, code) in [
        ("main", "protected_branch"),
        ("other", "branch_prefix_not_allowed"),
    ] {
        let mut args = put_file_args();
        args["branch"] = json!(branch);
        let err = host.invoke_err("s1", "github_put_file", args.clone());
        assert_eq!(err.code, code);
        let err = run(api::dispatch(&host, services::GITHUB, "put_file", args)).unwrap_err();
        assert_eq!(err.code, code);
        let mut project = demo_project();
        project.git_branch = Some(branch.into());
        *host.project.lock().unwrap() = Some(project);
        let err = host.invoke_err("s1", "github_push", json!({}));
        assert_eq!(err.code, code);
    }
    let mut args = put_file_args();
    args["branch"] = Value::Null;
    let err = run(api::dispatch(&host, services::GITHUB, "put_file", args)).unwrap_err();
    assert_eq!(err.code, "branch_required");
    assert!(host.invoke("s1", "github_put_file", put_file_args()).ok);
    let edit = desktop_form(&host, "ask", Some("Octocat/Demo"));
    assert_eq!(submit(&host, &edit)["ok"], true);
    assert!(issue(&host, "s1").pending.is_some());
}

#[test]
fn invalid_or_duplicate_repository_rules_are_rejected() {
    let host = ApprovalHost::configured();
    for (field, bad) in [
        ("repository", "a/b/c"),
        ("prefixes", "../"),
        ("protected", "bad name"),
    ] {
        let mut req = desktop_form(&host, "ask", None);
        let id = format!("{}-{field}", req["payload"]["form_id"].as_str().unwrap());
        req["payload"]["fields"][id] = json!(bad);
        assert_eq!(submit(&host, &req)["ok"], false);
    }
    assert_eq!(submit(&host, &desktop_form(&host, "ask", None))["ok"], true);
    assert_eq!(
        submit(&host, &desktop_form(&host, "full_access", None))["ok"],
        false
    );
    assert!(issue(&host, "s1").pending.is_some());
}

struct RuntimeHost {
    desktop: ApprovalHost,
    cloud: Mutex<Value>,
    calls: Mutex<Vec<Value>>,
}

impl RuntimeHost {
    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        if service == services::RUNTIMES && method == "list" {
            return Ok(json!({"runtimes":[{
                "id":"cloud","label":"Cloud","plugin_id":"test","service":"test.runtime",
                "icon":"","description":"","readiness":"ready","capabilities":["integration_settings_v1"]
            }]}));
        }
        if service != "test.runtime" || method != "integration_settings" {
            return self.desktop.handle_call(service, method, input);
        }
        assert_eq!(input["integration"], "github");
        let mut cloud = self.cloud.lock().unwrap();
        if input["action"] != "status" {
            let payload = &input["payload"];
            assert_eq!(
                payload["expected_generation"],
                cloud["credential_generation"]
            );
            assert_eq!(
                payload["expected_policy_revision"],
                cloud["policy_revision"]
            );
            cloud["repo_policies"] = match input["action"].as_str() {
                Some("set-repo-policy") => json!([payload["repo_policy"]]),
                Some("delete-repo-policy") => json!([]),
                _ => return Err(HostError::new("unknown_action", "invalid action")),
            };
            cloud["policy_revision"] = json!(cloud["policy_revision"].as_u64().unwrap() + 1);
            self.calls.lock().unwrap().push(input);
        }
        Ok(json!({"ok":true,"data":*cloud}))
    }

    fn edit(&self, access: &str, repo: Option<&str>) -> Value {
        let settings = run(api::dispatch(
            self,
            services::GITHUB,
            "render_ui",
            json!({}),
        ))
        .unwrap();
        form(&settings["root"], access, repo)
    }

    fn save(&self, req: Value) -> Value {
        run(api::dispatch(self, services::GITHUB, "ui_action", req)).unwrap()
    }
}

impl Host for RuntimeHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        Box::pin(std::future::ready(self.handle(service, method, input)))
    }
    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<(), HostError>> {
        self.desktop.emit(topic, data)
    }
}

#[test]
fn desktop_cloud_controls_forward_cas_and_reject_stale_forms() {
    let host = RuntimeHost {
        desktop: ApprovalHost::configured_ask(),
        cloud: Mutex::new(
            json!({"connected":true,"credential_generation":3,"policy_revision":7,"policy":"ask"}),
        ),
        calls: Mutex::new(Vec::new()),
    };
    let req = host.edit("full_access", None);
    assert_eq!(host.save(req.clone())["ok"], true);
    assert_eq!(host.save(req)["ok"], false);
    let repo = Some("Octocat/Demo");
    let edit = host.edit("read_only", repo);
    assert_eq!(host.save(edit)["ok"], true);
    let delete = host.edit("", repo);
    host.cloud.lock().unwrap()["credential_generation"] = json!(4);
    assert_eq!(host.save(delete)["ok"], false);
    assert_eq!(host.save(host.edit("", repo))["ok"], true);
    let calls = host.calls.lock().unwrap();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0]["payload"]["repo_policy"]["access"], "full_access");
    assert_eq!(
        calls[0]["payload"]["repo_policy"]["protected_branches"],
        json!(["main", "release"])
    );
    assert_eq!(calls[1]["payload"]["repo_policy"]["access"], "read_only");
    assert_eq!(calls[2]["payload"]["owner"], "Octocat");
    assert_eq!(calls[2]["payload"]["repo"], "Demo");
    assert!(issue(&host.desktop, "s1").pending.is_some());
}

fn verify_repo_scope(host: &ApprovalHost) {
    assert!(issue(host, "s1").ok);
    assert!(issue(host, "s2").ok);
    *host.project.lock().unwrap() = Some(demo_project());
    assert!(host.invoke("s1", "github_push", json!({})).ok);
    assert!(
        run(api::dispatch(
            host,
            services::GITHUB,
            "put_file",
            put_file_args()
        ))
        .is_ok()
    );
    let other = host.invoke("s2", "github_create_repo", json!({"name":"other"}));
    assert!(other.pending.is_some());
}

#[test]
fn protected_merge_target_blocks_tools_and_direct_api() {
    let host = ApprovalHost::configured();
    assert_eq!(
        submit(&host, &desktop_form(&host, "full_access", None))["ok"],
        true
    );
    let args = json!({"owner":"octocat","repo":"demo","number":7});
    let direct = run(api::dispatch(
        &host,
        services::GITHUB,
        "merge_pr",
        args.clone(),
    ))
    .unwrap_err();
    assert_eq!(direct.code, "protected_branch");
    assert_eq!(
        host.invoke_err("s1", "github_merge_pr", args).code,
        "protected_branch"
    );
    assert!(host.mutations().is_empty());
}
