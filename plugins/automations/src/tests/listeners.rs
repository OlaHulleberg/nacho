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
