use super::*;
use crate::github_authority::hooks::{self, Delivery};

const ID: &str = "listener-0123456789abcdef0123456789abcdef";
const BODY: &str = r#"{"repository":{"full_name":"octo/review"},"action":"opened","number":42}"#;
const SIGNATURE: &str = "sha256=bcb26042f5280646ed2df9cf1618d58bfb63aaa10a4e1da875ab08999e4c85b1";

fn setup() -> (FakeHost, Db, Value) {
    let host = FakeHost::new();
    let db = db();
    host.enqueue(200, json!({"login":"octo"}));
    let view = block_on(service::settings_post(&host, &db, connect_payload(0, 0))).unwrap();
    let input = json!({
        "id":ID,"session":"review","repository":"octo/review","events":["pull_request","issues"],
        "active":true,"delete":false,"expected_generation":view.credential_generation,
        "expected_policy_revision":view.policy_revision,"origin":"https://my.worker.example"
    });
    (host, db, input)
}

fn config(host: &FakeHost, index: usize) -> Value {
    let requests = host.requests.lock().unwrap();
    serde_json::from_str(requests[index]["body"].as_str().unwrap()).unwrap()
}

fn provision(host: &FakeHost, db: &Db, input: Value, device: Option<String>) -> String {
    host.enqueue(201, json!("echo-hook"));
    let result = block_on(hooks::sync(host, db, input, device.clone())).unwrap();
    assert_eq!(result, json!({"local":device.is_some(),"hook_id":123}));
    let body = config(host, 1);
    let reqs = host.requests.lock().unwrap();
    assert_eq!(reqs[1]["method"], "POST");
    assert_eq!(
        reqs[1]["url"],
        "https://api.github.com/repos/octo/review/hooks"
    );
    assert_eq!(body["events"], json!(["pull_request", "issues"]));
    assert_eq!(body["config"]["insecure_ssl"], "0");
    assert_eq!(body["config"]["content_type"], "json");
    assert_eq!(body["config"]["secret"].as_str().unwrap().len(), 64);
    body["config"]["url"]
        .as_str()
        .unwrap()
        .strip_prefix("https://my.worker.example/hooks/github/")
        .unwrap()
        .into()
}

fn sign_fixture(db: &Db) {
    db.exec(
        "UPDATE github_managed_hooks SET record=json_set(record,'$.secret',?)",
        vec!["test-hook-signing-key-only".into()],
    )
    .unwrap();
}

fn receive(db: &Db, route: &str, body: &str) -> Delivery {
    let header = |key: &str| match key {
        "x-hub-signature-256" => Some(SIGNATURE.to_owned()),
        "x-github-delivery" => Some("delivery-1".to_owned()),
        "x-github-event" => Some("pull_request".to_owned()),
        _ => None,
    };
    hooks::accept(db, route, header, body.as_bytes().to_owned()).unwrap()
}

#[test]
fn cloud_forwarding_uses_signed_bytes_and_stored_thread_only() {
    let (host, db, input) = setup();
    let route = provision(&host, &db, input, None);
    sign_fixture(&db);
    assert!(matches!(
        receive(&db, "wrong", BODY),
        Delivery::Complete(404)
    ));
    assert!(matches!(
        receive(&db, &route, &format!("{BODY} ")),
        Delivery::Complete(401)
    ));
    assert!(matches!(
        receive(&db, &route, &"x".repeat(1_048_577)),
        Delivery::Complete(413)
    ));
    let Delivery::Forward(req) = receive(&db, &route, BODY) else {
        panic!("no delivery")
    };
    assert_eq!(req.id, ID);
    assert_eq!(req.session, "review");
    assert_eq!(req.body, BODY);
    assert_eq!(req.event, "pull_request");
    db.exec("UPDATE github_cloud_account SET connected=0", vec![])
        .unwrap();
    assert!(matches!(
        receive(&db, &route, BODY),
        Delivery::Complete(410)
    ));
}

#[test]
fn offline_delivery_is_bound_to_device_and_acknowledged_after_processing() {
    let (host, db, input) = setup();
    let route = provision(&host, &db, input.clone(), Some("desktop".into()));
    sign_fixture(&db);
    assert!(matches!(
        receive(&db, &route, BODY),
        Delivery::Complete(202)
    ));
    assert!(matches!(
        receive(&db, &route, BODY),
        Delivery::Complete(204)
    ));
    let query = json!({"id":ID,"session":"review"});
    assert!(hooks::pull(&db, query.clone(), "other").is_err());
    assert!(hooks::pull(&db, json!({"id":ID,"session":"elsewhere"}), "desktop").is_err());
    assert!(block_on(hooks::sync(&host, &db, input, None)).is_err());
    let first = hooks::pull(&db, query.clone(), "desktop").unwrap();
    assert_eq!(first["request"]["body"], BODY);
    assert_eq!(first, hooks::pull(&db, query.clone(), "desktop").unwrap());
    hooks::pull(
        &db,
        json!({"id":ID,"session":"review","ack":first["receipt"]}),
        "desktop",
    )
    .unwrap();
    assert!(hooks::pull(&db, query, "desktop").unwrap()["request"].is_null());
}

#[test]
fn sync_preserves_signing_key_and_removes_only_the_assigned_hook() {
    let (host, db, mut input) = setup();
    let route = provision(&host, &db, input.clone(), None);
    let owned = json!({"id":123,"config":{"url":format!("https://my.worker.example/hooks/github/{route}")}});
    let key = config(&host, 1)["config"]["secret"].clone();
    for active in [false, true] {
        input["active"] = json!(active);
        input["events"] = json!(["push"]);
        host.enqueue(200, owned.clone());
        host.enqueue(200, json!("echo-hook"));
        block_on(hooks::sync(&host, &db, input.clone(), None)).unwrap();
        let index = host.requests.lock().unwrap().len() - 1;
        let body = config(&host, index);
        assert_eq!(host.requests.lock().unwrap()[index]["method"], "PATCH");
        assert_eq!(body["config"]["secret"], key);
        assert_eq!(body["events"], json!(["push"]));
        assert_eq!(body["active"], active);
    }
    input["delete"] = json!(true);
    host.enqueue(
        200,
        json!({"id":123,"config":{"url":"https://unrelated.example"}}),
    );
    assert!(block_on(hooks::sync(&host, &db, input.clone(), None)).is_err());
    host.enqueue(200, owned);
    host.enqueue(204, Value::Null);
    let res = block_on(hooks::sync(&host, &db, input, None)).unwrap();
    assert_eq!(res, json!({"deleted":true}));
    let requests = host.requests.lock().unwrap();
    let deletes: Vec<_> = requests
        .iter()
        .filter(|r| r["method"] == "DELETE")
        .collect();
    assert_eq!(deletes.len(), 1);
    assert_eq!(
        deletes[0]["url"],
        "https://api.github.com/repos/octo/review/hooks/123"
    );
    assert!(matches!(
        receive(&db, &route, BODY),
        Delivery::Complete(404)
    ));
}

#[test]
fn stale_or_malformed_changes_fail_closed_and_ambiguous_create_is_recovered() {
    let (host, db, input) = setup();
    for (field, bad) in [
        ("expected_generation", json!(33)),
        ("session", json!("../other")),
        ("repository", json!("octo/..")),
        ("origin", json!("http://insecure")),
        ("events", json!(["*"])),
    ] {
        let mut invalid = input.clone();
        invalid[field] = bad;
        assert!(block_on(hooks::sync(&host, &db, invalid, None)).is_err());
    }
    assert_eq!(host.requests.lock().unwrap().len(), 1);
    host.enqueue(500, json!({"error":"private detail"}));
    let err = block_on(hooks::sync(&host, &db, input.clone(), None)).unwrap_err();
    assert!(!err.message.contains("private detail"));
    let url = config(&host, 1)["config"]["url"].clone();
    host.enqueue(200,json!([{"id":999,"config":{"url":"https://other.example"}},{"id":123,"config":{"url":url}}]));
    host.enqueue(200, json!("echo-hook"));
    block_on(hooks::sync(&host, &db, input, None)).unwrap();
    let reqs = host.requests.lock().unwrap();
    assert_eq!(reqs[2]["method"], "GET");
    assert_eq!(reqs[3]["method"], "PATCH");
    assert_eq!(
        reqs[3]["url"],
        "https://api.github.com/repos/octo/review/hooks/123"
    );
}

#[test]
fn refused_create_does_not_leave_an_undeletable_listener() {
    let (host, db, mut input) = setup();
    host.enqueue(403, json!({"message":"secret internal detail"}));
    let err = block_on(hooks::sync(&host, &db, input.clone(), None)).unwrap_err();
    assert!(err.message.contains("Webhooks"));
    assert!(!err.message.contains("internal detail"));
    input["delete"] = json!(true);
    let result = block_on(hooks::sync(&host, &db, input, None)).unwrap();
    assert_eq!(result, json!({"deleted":true}));
    assert_eq!(host.requests.lock().unwrap().len(), 2);
}

#[test]
fn offline_queue_is_bounded_and_expires_before_pickup() {
    let (host, db, input) = setup();
    let route = provision(&host, &db, input, Some("desktop".into()));
    sign_fixture(&db);
    for n in 0..32 {
        db.exec(
            "INSERT INTO github_hook_inbox (hook,delivery,event,body,created_ms) VALUES(?,?,?,?,?)",
            vec![
                ID.into(),
                format!("delivery-{n}-queued").into(),
                "push".into(),
                "{}".into(),
                service::now_ms().into(),
            ],
        )
        .unwrap();
    }
    assert!(matches!(
        receive(&db, &route, BODY),
        Delivery::Complete(429)
    ));
    db.exec("UPDATE github_hook_inbox SET created_ms=0", vec![])
        .unwrap();
    let result = hooks::pull(&db, json!({"id":ID,"session":"review"}), "desktop").unwrap();
    assert!(result["request"].is_null());
    assert!(matches!(
        receive(&db, &route, BODY),
        Delivery::Complete(202)
    ));
}
