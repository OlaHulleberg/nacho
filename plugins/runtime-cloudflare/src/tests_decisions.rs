use super::*;

fn http(status: u16, body: Value) -> Value {
    json!({"status": status, "headers": {}, "body": body.to_string()})
}

fn decision_record(id: &str) -> Value {
    json!({
        "id": id,
        "request": {
            "session_id": "root",
            "root_session_id": "root",
            "title": "Cloud decision",
            "summary": "Approve something",
            "kind": {
                "kind": "approval",
                "actions": [{"id": "accept", "label": "Accept", "accepted": true}]
            },
            "handler": {"service": "service.github", "method": "resolve_decision"}
        },
        "status": "pending",
        "step": 0,
        "answers": [],
        "created_at_ms": 1
    })
}

fn capable_host() -> FakeHost {
    let host = with_config();
    let mut cfg = host.config().unwrap();
    cfg.observed = Some(crate::release::Observation {
        capabilities: vec!["cloud_decisions_v1".into()],
        worker_api: 6,
        release: None,
        observed_at_ms: 1,
        highest_sequence: 0,
        manifest_digest: None,
    });
    host.store
        .lock()
        .unwrap()
        .insert(
            ("runtime_cf".to_owned(), "config".to_owned()),
            serde_json::to_value(cfg).unwrap(),
        );
    host
}

fn deployment(host: &FakeHost) -> String {
    host.config()
        .and_then(|cfg| cfg.account_id)
        .unwrap_or_default()
}

fn projections(host: &FakeHost) -> Vec<(String, Value)> {
    host.store
        .lock()
        .unwrap()
        .iter()
        .filter(|((ns, _), _)| ns == "decision_projections")
        .map(|((_, key), value)| (key.clone(), value.clone()))
        .collect()
}

fn seed_projection(host: &FakeHost, root: &str, id: &str) {
    let value = json!({
        "deployment": deployment(host),
        "root_session_id": root,
        "runtime_id": "cloudflare",
        "decision": decision_record(id),
        "fetched_at_ms": 1
    });
    host.store.lock().unwrap().insert(
        ("decision_projections".to_owned(), format!("proj-{id}")),
        value,
    );
}

#[test]
fn cloud_decisions_reconcile_redacts_and_clears_on_tombstone() {
    let host = capable_host();
    let cfg = host.config().unwrap();
    host.http_responses
        .lock()
        .unwrap()
        .push_back(http(
            200,
            json!({"roots":[{"root_session_id":"root","revision":2,"has_pending":true}],"next":null}),
        ));
    host.http_responses.lock().unwrap().push_back(http(
        200,
        json!({"decisions":[decision_record("cloud-dec-1")]}),
    ));
    block_on(crate::decisions::reconcile(&host, &cfg)).unwrap();
    let entries = projections(&host);
    assert_eq!(entries.len(), 1);
    let entry = &entries[0].1;
    assert_eq!(entry["deployment"], deployment(&host));
    assert_eq!(entry["root_session_id"], "root");
    assert_eq!(entry["runtime_id"], "cloudflare");
    assert_eq!(entry["decision"]["id"], "cloud-dec-1");
    assert_eq!(entry["decision"]["request"]["handler"], json!({}));
    assert_eq!(host.http_requests().len(), 2);
    assert_eq!(host.http_requests()[0]["method"], "GET");
    assert!(
        host.http_requests()[0]["url"]
            .as_str()
            .unwrap()
            .ends_with("/sync/decision-roots?limit=200")
    );
    assert_eq!(host.http_requests()[1]["method"], "POST");
    assert!(
        host.http_requests()[1]["url"]
            .as_str()
            .unwrap()
            .ends_with("/sessions/root/service/service.decisions/list")
    );
    block_on(crate::decisions::handle_changed(
        &host,
        &cfg,
        &json!({"type":"decisions_changed","root_session_id":"root","revision":2,"has_pending":true}),
    ))
    .unwrap();
    assert_eq!(host.http_requests().len(), 2);
    block_on(crate::decisions::handle_changed(
        &host,
        &cfg,
        &json!({"type":"decisions_changed","root_session_id":"root","revision":3,"has_pending":false,"deleted":true}),
    ))
    .unwrap();
    assert!(projections(&host).is_empty());
    assert!(
        host.emitted()
            .iter()
            .any(|topic| topic == topics::UI_UPDATED)
    );
}

#[test]
fn cloud_decisions_rehydrate_ephemeral_projection_for_unchanged_root() {
    let host = capable_host();
    let cfg = host.config().unwrap();
    for _ in 0..2 {
        host.http_responses.lock().unwrap().push_back(http(
            200,
            json!({"roots":[{"root_session_id":"root","revision":2,"has_pending":true}],"next":null}),
        ));
        host.http_responses.lock().unwrap().push_back(http(
            200,
            json!({"decisions":[decision_record("cloud-dec-1")]}),
        ));
    }
    block_on(crate::decisions::reconcile(&host, &cfg)).unwrap();
    assert_eq!(projections(&host).len(), 1);
    host.store
        .lock()
        .unwrap()
        .retain(|(namespace, _), _| namespace != "decision_projections");
    block_on(crate::decisions::reconcile(&host, &cfg)).unwrap();
    assert_eq!(projections(&host).len(), 1);
    assert_eq!(host.http_requests().len(), 4);
}

#[test]
fn cloud_decisions_clear_on_reassignment_and_unmount() {
    let host = capable_host();
    seed_projection(&host, "root", "cloud-dec-1");
    host.store.lock().unwrap().insert(
        (
            "runtime_threads".to_owned(),
            "root".to_owned(),
        ),
        json!("local"),
    );
    block_on(crate::decisions::reconcile_assignments(&host));
    assert!(projections(&host).is_empty());
    seed_projection(&host, "root", "cloud-dec-2");
    block_on(crate::decisions::clear_all(&host));
    assert!(projections(&host).is_empty());
}

#[test]
fn cloud_decision_action_posts_exact_ui_action_and_refreshes_projection() {
    let host = capable_host();
    seed_projection(&host, "root", "cloud-dec-1");
    host.http_responses.lock().unwrap().push_back(http(
        200,
        json!({"ok":true,"message":"Resolved","data":{"status":"resolved"}}),
    ));
    host.http_responses
        .lock()
        .unwrap()
        .push_back(http(200, json!({"decisions":[]})));
    host.http_requests.lock().unwrap().clear();
    let value = dispatch(
        &host,
        "decision_action",
        json!({
            "runtime_id":"cloudflare",
            "root_session_id":"root",
            "session_id":"root",
            "decision_id":"cloud-dec-1",
            "action_id":"resolve",
            "payload":{"request_id":"cloud-dec-1","action_id":"accept"}
        }),
    )
    .unwrap();
    assert_eq!(value["ok"], true, "{value}");
    let requests = host.http_requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["method"], "POST");
    assert_eq!(
        requests[0]["url"],
        format!("{}/sessions/root/ui/action", worker_url().trim_end_matches('/'))
    );
    assert_eq!(requests[0]["headers"]["authorization"], "Bearer ndev_test");
    let body: Value = serde_json::from_str(requests[0]["body"].as_str().unwrap()).unwrap();
    assert_eq!(body["service"], "service.decisions");
    assert_eq!(body["plugin_id"], "nacho.decisions");
    assert_eq!(body["action_id"], "resolve");
    assert_eq!(body["payload"]["request_id"], "cloud-dec-1");
    assert!(
        requests[1]["url"]
            .as_str()
            .unwrap()
            .ends_with("/sessions/root/service/service.decisions/list")
    );
    assert!(projections(&host).is_empty());
}

fn action_request(root: &str, id: &str, action_id: &str, payload: Value) -> Value {
    json!({
        "runtime_id":"cloudflare",
        "root_session_id":root,
        "decision_id":id,
        "action_id":action_id,
        "payload":payload
    })
}

#[test]
fn cloud_decision_action_conflict_clears_projection() {
    let host = capable_host();
    seed_projection(&host, "root", "cloud-dec-1");
    host.http_responses.lock().unwrap().push_back(http(
        409,
        json!({"error":"conflict","message":"This decision changed. Reload and try again."}),
    ));
    host.http_responses
        .lock()
        .unwrap()
        .push_back(http(200, json!({"decisions":[]})));
    host.http_requests.lock().unwrap().clear();
    let value = dispatch(
        &host,
        "decision_action",
        action_request("root", "cloud-dec-1", "accept", json!({"request_id":"cloud-dec-1"})),
    )
    .unwrap();
    assert_eq!(value["ok"], false, "{value}");
    assert_eq!(value["message"], "This decision changed. Reload and try again.");
    assert!(projections(&host).is_empty());
    assert_eq!(host.http_requests().len(), 2);
}

#[test]
fn cloud_decision_action_offline_clears_projection_without_local_fallback() {
    let host = capable_host();
    seed_projection(&host, "root", "cloud-dec-2");
    host.http_requests.lock().unwrap().clear();
    let offline = dispatch(
        &host,
        "decision_action",
        action_request("root", "cloud-dec-2", "resolve", json!({"request_id":"cloud-dec-2"})),
    )
    .unwrap();
    assert_eq!(offline["ok"], false, "{offline}");
    assert!(
        offline["message"]
            .as_str()
            .is_some_and(|message| message.contains("could not be delivered"))
    );
    assert!(projections(&host).is_empty());
    assert!(
        host.http_requests().iter().any(|request| request["url"]
            .as_str()
            .unwrap_or_default()
            .ends_with("/ui/action"))
    );
    assert!(
        !host
            .store
            .lock()
            .unwrap()
            .keys()
            .any(|(ns, _)| ns == "decisions")
    );
}
#[test]
fn cloud_decision_action_rejects_mismatched_route_without_posting() {
    let host = capable_host();
    seed_projection(&host, "root", "cloud-dec-1");
    host.http_requests.lock().unwrap().clear();
    let value = dispatch(
        &host,
        "decision_action",
        json!({
            "runtime_id":"cloudflare",
            "root_session_id":"root",
            "decision_id":"cloud-dec-1",
            "action_id":"resolve",
            "payload":{"request_id":"other"}
        }),
    )
    .unwrap();
    assert_eq!(value["ok"], false, "{value}");
    assert!(
        host.http_requests()
            .iter()
            .all(|request| !request["url"]
                .as_str()
                .unwrap_or_default()
                .ends_with("/ui/action"))
    );
}

#[test]
fn thread_approval_action_is_forwarded_to_the_selected_root() {
    let host = capable_host();
    seed_projection(&host, "root", "cloud-dec-1");
    host.http_responses.lock().unwrap().extend([
        http(200, json!({"ok":true})),
        http(200, json!({"decisions":[]})),
    ]);
    let req = action_request(
        "root",
        "cloud-dec-1",
        "always_accept_thread",
        json!({"request_id":"cloud-dec-1"}),
    );
    let result = dispatch(&host, "decision_action", req).unwrap();
    assert_eq!(result["ok"], true, "{result}");
    let request = host.http_requests().remove(0);
    let body: Value = serde_json::from_str(request["body"].as_str().unwrap()).unwrap();
    assert_eq!(body["action_id"], "always_accept_thread");
    assert_eq!(body["payload"]["request_id"], "cloud-dec-1");
}
