use super::*;

const NS: &str = "decision_projections";

fn record(id: &str, status: &str) -> Value {
    json!({
        "id": id, "status": status, "created_at_ms": 123,
        "request": {
            "session_id": "root", "root_session_id": "root", "title": "Pick a color",
            "kind": {"kind":"questionnaire", "steps":[
                {"id":"color", "title":"Color", "input":{"type":"text"}}
            ]}
        }
    })
}

fn submit(reply: Value) -> (FakeHost, Value) {
    let host = with_config();
    for id in ["one", "two"] {
        host.store.lock().unwrap().insert(
            (NS.to_owned(), id.to_owned()),
            json!({
                "deployment": "a".repeat(32), "root_session_id": "root",
                "runtime_id": crate::manifest::RUNTIME_ID, "decision": record(id, "pending")
            }),
        );
    }
    host.http_responses.lock().unwrap().push_back(json!({
        "status": 200, "headers": {}, "body": reply.to_string()
    }));
    let result = dispatch(
        &host,
        "decision_action",
        json!({
            "runtime_id": crate::manifest::RUNTIME_ID,
            "root_session_id": "root", "session_id": "root", "decision_id": "one",
            "action_id": "resolve", "payload": {
                "request_id": "one", "answers": [{"step_id":"color", "text":"Blue"}]
            }
        }),
    )
    .unwrap();
    (host, result)
}

#[test]
fn confirmed_reply_removes_only_the_answered_projection_without_refetching() {
    let (host, result) = submit(json!({"ok":true, "data":record("one", "resolved")}));
    assert_eq!(result["ok"], true);
    assert_eq!(host.http_requests().len(), 1);
    assert!(host.stored(NS, "one").is_none());
    assert!(host.stored(NS, "two").is_some());
    assert!(
        host.emitted
            .lock()
            .unwrap()
            .iter()
            .any(|s| s == nacho_contracts::topics::UI_UPDATED)
    );
}

#[test]
fn unconfirmed_reply_refreshes_and_offline_refresh_does_not_erase_pending_cards() {
    for reply in [
        json!({"ok":false, "message":"Retry"}),
        json!({"ok":true, "data":record("two", "resolved")}),
        json!({"ok":true, "data":record("one", "pending")}),
    ] {
        let (host, _) = submit(reply);
        assert_eq!(host.http_requests().len(), 2);
        assert!(host.stored(NS, "one").is_some());
        assert!(host.stored(NS, "two").is_some());
    }
}
