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
