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
fn scopes_and_filters_before_scheduling_delivery() {
    let host = FakeHost::default();
    let item = tool(&host, "create", config()).unwrap();
    let id = item["id"].as_str().unwrap();
    assert_eq!(item["hook_id"], 42);
    assert!(item.get("webhook_url").is_none());
    assert!(item.get("secret_binding").is_none());
    let mut wrong = request(id, 1);
    wrong.session = "elsewhere".into();
    assert_eq!(deliver(&host, wrong), 404);
    for (number, path, value) in [
        (1, "/repository/full_name", json!("wrong/repo")),
        (2, "/action", json!("closed")),
        (3, "/pull_request/draft", json!(true)),
    ] {
        let mut req = request(id, number);
        let mut data = payload(number);
        *data.pointer_mut(path).unwrap() = value;
        req.body = data.to_string();
        assert_eq!(deliver(&host, req), 204);
    }
    assert!(host.timers.lock().unwrap().is_empty());
}

#[test]
fn rejects_replays_without_spending_another_run() {
    let host = FakeHost::default();
    let item = tool(&host, "create", config()).unwrap();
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
fn lifecycle_pauses_queued_wakes_and_limits_delivery_to_busy_thread() {
    let host = FakeHost {
        running: true,
        ..Default::default()
    };
    let item = tool(&host, "create", config()).unwrap();
    let id = item["id"].as_str().unwrap();
    let args = json!({"id":id});
    tool(&host, "update", json!({"id":id,"max_runs":1,"prompt":null})).unwrap();
    assert_eq!(deliver(&host, request(id, 1)), 202);
    assert_eq!(deliver(&host, request(id, 2)), 410);
    tool(&host, "pause", args.clone()).unwrap();
    run(listener::tick(&host, id)).unwrap();
    assert!(host.steer.lock().unwrap().is_empty());
    assert_eq!(deliver(&host, request(id, 3)), 410);
    tool(&host, "resume", args.clone()).unwrap();
    run(listener::tick(&host, id)).unwrap();
    assert_eq!(deliver(&host, request(id, 4)), 410);
    let steer = host.steer.lock().unwrap();
    assert_eq!(steer[0]["content"], "PR #1");
    assert_eq!(steer[0]["automation"]["name"], "New work");
    assert!(host.sent.lock().unwrap().is_empty());
    tool(&host, "delete", args).unwrap();
    assert_eq!(deliver(&host, request(id, 5)), 404);
}

#[test]
fn previews_are_side_effect_free_and_scripts_fail_closed() {
    let host = FakeHost::default();
    let item = tool(&host, "create", config()).unwrap();
    let id = item["id"].as_str().unwrap();
    let mut data = payload(2);
    data["ref"] = json!("refs/heads/main");
    let test = json!({"id":id,"event":"push","payload":data});
    assert_eq!(tool(&host, "test", test).unwrap()["matches"], true);
    assert!(tool(&host, "update", json!({"id":id,"code":"if ("})).is_err());
    tool(&host, "update", json!({"id":id,"code":"loop {}"})).unwrap();
    assert_eq!(deliver(&host, request(id, 4)), 422);
    let result = tool(&host, "list", json!({})).unwrap();
    assert_eq!(result["listeners"][0]["last_status"], "filter_error");
    assert_eq!(result["listeners"][0]["run_count"], 0);
    assert!(host.timers.lock().unwrap().is_empty());
    let code = "payload.description";
    tool(
        &host,
        "update",
        json!({"id":id,"code":code,"prompt":"Data: {{output}}"}),
    )
    .unwrap();
    data["description"] = json!(r#"{{event}}"; throw "no";"#);
    let result = tool(
        &host,
        "test",
        json!({"id":id,"event":"push","payload":data}),
    )
    .unwrap();
    assert_eq!(result["prompt"], r#"Data: {{event}}"; throw "no";"#);
}

#[test]
fn documented_reviewer_matches_a_pr_and_skips_a_bot() {
    let host = FakeHost::default();
    let docs = include_str!("../../../../docs/github-listeners.md");
    let example = docs
        .split("```json")
        .nth(1)
        .unwrap()
        .split("```")
        .next()
        .unwrap();
    let item = tool(&host, "create", serde_json::from_str(example).unwrap()).unwrap();
    let mut args: Value = serde_json::from_str(
        docs.split("```json")
            .nth(3)
            .unwrap()
            .split("```")
            .next()
            .unwrap(),
    )
    .unwrap();
    args["id"] = item["id"].clone();
    let preview = tool(&host, "test", args.clone()).unwrap();
    assert!(
        preview["prompt"]
            .as_str()
            .unwrap()
            .starts_with("Review PR #42 at abc123 in OlaHulleberg/nacho")
    );
    args["payload"]["sender"]["type"] = json!("Bot");
    assert_eq!(tool(&host, "test", args).unwrap()["matches"], false);
}

#[test]
fn retry_leases_bound_failures_and_release_the_delivery_for_redelivery() {
    let host = FakeHost {
        fail_dispatch: true,
        ..Default::default()
    };
    let item = tool(&host, "create", config()).unwrap();
    let id = item["id"].as_str().unwrap();
    assert_eq!(deliver(&host, request(id, 1)), 202);
    for expected in 1..=3 {
        run(listener::tick(&host, id)).unwrap();
        run(listener::tick(&host, id)).unwrap();
        assert_eq!(host.sent.lock().unwrap().len(), expected);
        host.time_offset
            .fetch_add(5_000, std::sync::atomic::Ordering::Relaxed);
    }
    let view = tool(&host, "list", json!({})).unwrap();
    assert_eq!(view["listeners"][0]["last_status"], "delivery_failed");
    assert_eq!(view["listeners"][0]["run_count"], 0);
    assert_eq!(deliver(&host, request(id, 1)), 202);
}

#[test]
fn expired_or_paused_inbox_does_not_send_and_overflow_is_explicit() {
    let host = FakeHost::default();
    let mut recipe = config();
    recipe["expires_at_ms"] = json!(NOW + 100);
    let item = tool(&host, "create", recipe).unwrap();
    let id = item["id"].as_str().unwrap();
    let mut ping = request(id, 0);
    ping.event = "ping".into();
    assert_eq!(deliver(&host, ping), 204);
    for n in 1..=16 {
        assert_eq!(deliver(&host, request(id, n)), 202);
    }
    assert_eq!(deliver(&host, request(id, 17)), 429);
    host.time_offset
        .store(100, std::sync::atomic::Ordering::Relaxed);
    run(listener::tick(&host, id)).unwrap();
    assert!(host.sent.lock().unwrap().is_empty());
    assert_eq!(deliver(&host, request(id, 17)), 410);
}

#[test]
fn failed_setup_can_be_resumed_without_changing_identity_or_leaking_prompts() {
    let host = FakeHost::default();
    host.fail_sync
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let error = tool(&host, "create", config()).unwrap_err();
    assert!(error.message.contains("Webhooks: write required"));
    let items = tool(&host, "list", json!({})).unwrap();
    let item = &items["listeners"][0];
    assert_eq!(item["status"], "setup_failed");
    let id = item["id"].as_str().unwrap();
    assert_eq!(deliver(&host, request(id, 1)), 410);
    assert!(host.timers.lock().unwrap().is_empty());
    let first = host.syncs.lock().unwrap()[0].clone();
    assert_eq!(first["events"], json!(["pull_request", "push"]));
    assert!(first.get("code").is_none());
    assert!(first.get("prompt").is_none());
    host.fail_sync
        .store(false, std::sync::atomic::Ordering::Relaxed);
    let resumed = tool(&host, "resume", json!({"id":id})).unwrap();
    assert_eq!(resumed["id"], id);
    assert_eq!(resumed["status"], "active");
    assert_eq!(deliver(&host, request(id, 1)), 202);
    host.fail_sync
        .store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(tool(&host, "delete", json!({"id":id})).is_err());
    let items = tool(&host, "list", json!({})).unwrap();
    assert_eq!(items["listeners"][0]["pending_count"], 1);
    assert_eq!(items["listeners"][0]["last_status"], "sync_failed");
}

#[test]
fn delayed_approval_cannot_override_newer_listener_changes() {
    let host = FakeHost::default();
    let item = tool(&host, "create", config()).unwrap();
    let id = item["id"].as_str().unwrap();
    let stale = json!({"plan":{"id":id, "session":"review", "action":"listener_delete",
        "config":config(), "revision":1}});
    tool(&host, "update", json!({"id":id, "events":["push"]})).unwrap();
    assert_eq!(
        run(listener::apply(&host, stale)).unwrap_err().code,
        "conflict"
    );
    assert_eq!(host.syncs.lock().unwrap().len(), 2);
    assert_eq!(host.syncs.lock().unwrap()[1]["events"], json!(["push"]));
}
