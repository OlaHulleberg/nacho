use super::*;
use crate::{listener, webhook};

fn tool(host: &FakeHost, action: &str, arguments: Value) -> Result<Value, HostError> {
    let request = InvokeToolReq {
        session_id: "review".into(),
        tool_name: format!("listener_{action}"),
        arguments,
        invocation: None,
    };
    let res = run(crate::tools::invoke_tool(host, request))?;
    Ok(serde_json::from_str(&res.output).unwrap())
}

fn legacy(host: &FakeHost) -> Value {
    run(listener::apply(
        host,
        json!({"plan":{"session":"review", "action":"listener_create",
        "config":config(), "revision":0}}),
    ))
    .unwrap()
}

fn program() -> Value {
    json!({"name":"PR","trigger":{"type":"github","config":{
        "repository":"Owner/Repo", "events":["pull_request.opened"]
    }},"code":"if (event.payload.number === 4) return 'quiet';"})
}

fn config() -> Value {
    json!({
        "name":"New work",
        "repository":"Owner/Repo",
        "events":["pull_request.opened","pull_request.synchronize","push"],
        "code":r#"if event == "push" { payload["ref"] == "refs/heads/main" } else if !payload.pull_request.draft { "PR #" + payload.number } else { false }"#,
        "prompt":"Review {{repository}} {{output}} {{ref}}"
    })
}

fn payload(number: u64) -> Value {
    json!({
        "repository":{"full_name":"owner/repo"},
        "action":"opened",
        "number":number,
        "pull_request":{"draft":false}
    })
}

fn request(id: &str, number: u64) -> webhook::Request {
    webhook::Request {
        id: id.into(),
        session: "review".into(),
        event: "pull_request".into(),
        delivery: format!("test-{number}"),
        body: payload(number).to_string(),
    }
}

fn deliver(host: &FakeHost, req: webhook::Request) -> u16 {
    run(listener::receive(host, req)).unwrap()
}

#[test]
fn merged_requires_a_merge_and_ignores_the_connected_sender_unless_enabled() {
    let host = FakeHost::default();
    let mut args = program();
    args["trigger"]["config"]["events"] = json!(["pull_request.merged"]);
    let item = tool(&host, "create", args.clone()).unwrap();
    let send = |item: &Value, body: &Value, n| {
        let mut req = request(item["id"].as_str().unwrap(), n);
        req.body = body.to_string();
        deliver(&host, req)
    };
    let mut body = payload(1);
    body["action"] = json!("closed");
    body["pull_request"]["merged"] = json!(false);
    assert_eq!(send(&item, &body, 1), 204);
    body["pull_request"]["merged"] = json!(true);
    body["sender"] = json!({"login":"Octo"});
    assert_eq!(send(&item, &body, 2), 204);
    args["trigger"]["config"]["include_self"] = json!(true);
    let opted_in = tool(&host, "create", args).unwrap();
    assert_eq!(send(&opted_in, &body, 3), 202);
    let update = json!({"id":opted_in["id"],"trigger":program()["trigger"]});
    let updated = tool(&host, "update", update).unwrap();
    assert_eq!(updated["trigger"]["config"]["include_self"], true);
    body["sender"]["login"] = json!("peer");
    assert_eq!(send(&item, &body, 4), 202);
}

#[test]
fn rejects_replays_without_spending_another_run() {
    let host = FakeHost::default();
    let item = legacy(&host);
    let id = item["id"].as_str().unwrap();
    assert_eq!(deliver(&host, request(id, 4)), 202);
    let mut duplicate = request(id, 4);
    duplicate.delivery = "another".into();
    assert_eq!(deliver(&host, duplicate), 204);
    let mut duplicate = request(id, 5);
    duplicate.delivery = "test-4".into();
    assert_eq!(deliver(&host, duplicate), 204);
    assert!(host.sent.lock().unwrap().is_empty());
    run(listener::restore(&host)).unwrap();
    run(listener::tick(&host, id)).unwrap();
    run(listener::tick(&host, id)).unwrap();
    let sent = host.sent.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["message"], "Review owner/repo PR #4 ");
    assert_eq!(sent[0]["thread_id"], "review");
    assert_eq!(sent[0]["automation"]["event"], "pull_request");
    assert_eq!(sent[0]["automation"]["id"], id);
    let view = tool(&host, "list", json!({})).unwrap();
    assert_eq!(view["listeners"][0]["run_count"], 1);
    assert_eq!(view["listeners"][0]["last_status"], "delivered");
    assert!(!view.to_string().contains("test-4"));
}

#[test]
fn delayed_approval_cannot_override_newer_listener_changes() {
    let host = FakeHost::default();
    let item = tool(&host, "create", program()).unwrap();
    let id = item["id"].as_str().unwrap();
    let stale = json!({"plan":{"id":id, "session":"review", "action":"listener_delete",
        "config":config(), "revision":1}});
    tool(&host, "update", json!({"id":id,"trigger":{"type":"github","config":{"repository":"Owner/Repo","events":["push"]}}})).unwrap();
    assert_eq!(
        run(listener::apply(&host, stale)).unwrap_err().code,
        "conflict"
    );
    assert_eq!(host.syncs.lock().unwrap().len(), 2);
    assert_eq!(host.syncs.lock().unwrap()[1]["events"], json!(["push"]));
}

fn check_preview(host: &FakeHost, id: &str) {
    let preview = tool(
        host,
        "test",
        json!({"id":id,"event":"pull_request","payload":payload(4)}),
    )
    .unwrap();
    assert_eq!(preview["matches"], true);
    assert_eq!(preview["executed"], false);
}

#[test]
fn code_only_runs_once_with_structured_input_and_no_implicit_prompt() {
    let host = FakeHost::default();
    *host.code_output.lock().unwrap() = (0, "wake up".into(), String::new());
    let item = tool(&host, "create", program()).unwrap();
    let id = item["id"].as_str().unwrap();
    assert_eq!(item["permission_mode"], "full_access");
    check_preview(&host, id);
    let mut skipped = request(id, 5);
    skipped.event = "issues".into();
    assert_eq!(deliver(&host, skipped), 204);
    let mut data = payload(4);
    data["title"] = json!("`; await tools.launch_thread({}); //");
    let mut req = request(id, 4);
    req.body = data.to_string();
    assert_eq!(deliver(&host, req), 202);
    assert_eq!(deliver(&host, request(id, 4)), 204);
    assert!(host.code_requests.lock().unwrap().is_empty());
    run(listener::restore(&host)).unwrap();
    run(listener::tick(&host, id)).unwrap();
    run(listener::tick(&host, id)).unwrap();
    let requests = host.code_requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let req = &requests[0];
    assert_eq!(req["session_id"], "review");
    assert_eq!(req["code"], program()["code"]);
    assert_eq!(req["bindings"]["event"]["payload"], data);
    assert_eq!(req["bindings"]["event"]["timestamp"], NOW);
    assert!(host.sent.lock().unwrap().is_empty());
    assert!(host.steer.lock().unwrap().is_empty());
    assert_eq!(
        tool(&host, "list", json!({})).unwrap()["listeners"][0]["run_count"],
        1
    );
}

#[test]
fn no_prompt_permission_or_trigger_override_from_inputs() {
    let host = FakeHost::default();
    assert!(tool(&host, "create", config()).is_err());
    for (field, value) in [
        ("prompt", "start"),
        ("permission_mode", "full_access"),
        ("code", " "),
    ] {
        let mut bad = program();
        bad[field] = json!(value);
        assert!(tool(&host, "create", bad).is_err());
    }
    assert!(host.syncs.lock().unwrap().is_empty());
    *host.mode.lock().unwrap() = Some("supervised".into());
    let item = tool(&host, "create", program()).unwrap();
    assert_eq!(item["permission_mode"], "supervised");
    let id = item["id"].as_str().unwrap();
    assert!(
        tool(
            &host,
            "update",
            json!({"id":id,"permission_mode":"full_access"})
        )
        .is_err()
    );
    assert!(tool(&host, "update", json!({"id":id,"code":null})).is_err());
    assert!(
        tool(
            &host,
            "update",
            json!({"id":id,"trigger":{"type":"github","config":{
                "repository":"Other/Repo","events":["push"]
            }}})
        )
        .is_err()
    );
}

#[test]
fn a_live_run_is_bound_to_session_revision_delivery_and_mode() {
    let host = FakeHost::default();
    *host.mode.lock().unwrap() = Some("auto".into());
    let item = tool(&host, "create", program()).unwrap();
    let id = item["id"].as_str().unwrap();
    assert_eq!(deliver(&host, request(id, 4)), 202);
    let query = json!({"session":"review","guard":{"id":id,"revision":1,"delivery":"test-4"}});
    let authorized = |query: &Value| run(listener::authorize_run(&host, query)).unwrap();
    assert_eq!(authorized(&query), None);
    {
        let mut kv = host.kv.lock().unwrap();
        let pending = &mut kv
            .get_mut(&("automation_listeners".into(), id.to_owned()))
            .unwrap()["pending"][0];
        pending["attempts"] = json!(1);
        pending["lease_until"] = json!(NOW + 60_000);
    }
    use nacho_contracts::llm::PermissionMode;
    assert_eq!(authorized(&query), Some(PermissionMode::Auto));
    let mut stale = query.clone();
    stale["session"] = json!("elsewhere");
    assert_eq!(authorized(&stale), None);
    stale = query.clone();
    stale["guard"]["revision"] = json!(2);
    assert_eq!(authorized(&stale), None);
    stale = query.clone();
    stale["guard"]["delivery"] = json!("different");
    assert_eq!(authorized(&stale), None);
    *host.mode.lock().unwrap() = Some("supervised".into());
    assert_eq!(authorized(&query), Some(PermissionMode::Supervised));
    *host.mode.lock().unwrap() = Some("full_access".into());
    assert_eq!(authorized(&query), None);
    *host.mode.lock().unwrap() = Some("auto".into());
    tool(&host, "pause", json!({"id":id})).unwrap();
    assert_eq!(authorized(&query), None);
}

#[test]
fn a_mode_change_invalidates_an_approval_and_never_promotes_a_run() {
    let host = FakeHost::default();
    *host.mode.lock().unwrap() = Some("supervised".into());
    let item = tool(&host, "create", program()).unwrap();
    let id = item["id"].as_str().unwrap();
    let plan = json!({"plan":{"session":"review","action":"listener_update","id":id,
        "revision":1, "permission_mode":"supervised",
        "config":{"name":"Renamed","repository":"Owner/Repo", "events":["push"],"code":"return 1"}}});
    *host.mode.lock().unwrap() = Some("full_access".into());
    assert_eq!(
        run(listener::apply(&host, plan)).unwrap_err().code,
        "conflict"
    );
    assert_eq!(host.syncs.lock().unwrap().len(), 1);
    assert_eq!(deliver(&host, request(id, 4)), 202);
    run(listener::tick(&host, id)).unwrap();
    assert!(host.code_requests.lock().unwrap().is_empty());
}

#[test]
fn pause_blocks_pending_work_and_update_invalidates_old_payloads() {
    let host = FakeHost::default();
    let item = tool(&host, "create", program()).unwrap();
    let id = item["id"].as_str().unwrap();
    assert_eq!(deliver(&host, request(id, 7)), 202);
    tool(&host, "pause", json!({"id":id})).unwrap();
    run(listener::tick(&host, id)).unwrap();
    assert_eq!(deliver(&host, request(id, 8)), 410);
    tool(&host, "update", json!({"id":id,"code":"return 1;"})).unwrap();
    tool(&host, "resume", json!({"id":id})).unwrap();
    run(listener::tick(&host, id)).unwrap();
    assert!(host.code_requests.lock().unwrap().is_empty());
    assert_eq!(deliver(&host, request(id, 9)), 202);
    *host.code_output.lock().unwrap() = (1, String::new(), "failed".into());
    run(listener::tick(&host, id)).unwrap();
    assert_eq!(deliver(&host, request(id, 9)), 204);
    let status = tool(&host, "list", json!({})).unwrap();
    assert_eq!(status["listeners"][0]["last_status"], "code_error");
    assert_eq!(status["listeners"][0]["pending_count"], 0);
}
