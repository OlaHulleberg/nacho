use super::*;

fn managed_config(url: &str) -> CloudflareConfig {
    let mut cfg = config();
    cfg.worker_url = url.to_owned();
    cfg.observe(crate::release::Observation {
        capabilities: vec!["pool_revisions_v1".into()],
        worker_api: 6,
        release: Some(crate::release::Release {
            worker_api: 6,
            min_api: 6,
            max_api: 6,
            do_schema: 1,
            tag: crate::release::default_channel(),
            sequence: 1,
            git_sha: "0".repeat(40),
            build_id: "build-1".into(),
        }),
        observed_at_ms: crate::release::now_ms(),
        highest_sequence: 1,
        manifest_digest: None,
    });
    cfg
}

fn host_with_managed_config(url: &str) -> FakeHost {
    let host = FakeHost::default();
    let cfg = managed_config(url);
    host.store
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            ("runtime_cf".to_owned(), "config".to_owned()),
            serde_json::to_value(cfg).expect("config"),
        );
    host
}

fn strategy_op(strategy: &str) -> Value {
    json!({
        "service": "service.sandboxes",
        "method": "set_strategy",
        "input": { "strategy": strategy }
    })
}

fn http_ok(body: Value) -> Value {
    json!({ "status": 200, "headers": {}, "body": body.to_string() })
}

#[test]
fn cached_pool_revision_sends_single_post_without_projection_fetch() {
    let url = worker_url();
    let host = host_with_managed_config(&url);
    *host.http_responses.lock().unwrap() = vec![
        http_ok(json!({ "revision": 5 })),
        http_ok(json!({ "ok": true, "data": null })),
        http_ok(json!({ "ok": true, "data": null })),
        json!({
            "status": 200,
            "headers": { "x-pool-revision": "11" },
            "body": json!({ "providers": [] }).to_string()
        }),
        http_ok(json!({ "ok": true, "data": null })),
    ]
    .into();

    dispatch(&host, "pool_operation", strategy_op("manual")).unwrap();
    dispatch(&host, "pool_operation", strategy_op("round_robin")).unwrap();
    dispatch(
        &host,
        "pool_operation",
        json!({ "service": "service.sandboxes", "method": "list", "input": {} }),
    )
    .unwrap();
    dispatch(&host, "pool_operation", strategy_op("manual")).unwrap();

    let reqs = host.http_requests();
    assert_eq!(reqs.len(), 5);
    assert_eq!(reqs[0]["method"], "GET");
    assert!(reqs[0]["url"].as_str().unwrap().ends_with("/pool/projection"));
    assert_eq!(reqs[1]["method"], "POST");
    let first_body: Value = serde_json::from_str(reqs[1]["body"].as_str().unwrap()).unwrap();
    assert_eq!(first_body["expected_revision"], 5);
    assert_eq!(reqs[2]["method"], "POST");
    let second_body: Value = serde_json::from_str(reqs[2]["body"].as_str().unwrap()).unwrap();
    assert_eq!(second_body["expected_revision"], 6);
    assert_eq!(reqs[4]["method"], "POST");
    let third_body: Value = serde_json::from_str(reqs[4]["body"].as_str().unwrap()).unwrap();
    assert_eq!(third_body["expected_revision"], 11);
    let projection_calls = reqs
        .iter()
        .filter(|r| r["url"].as_str().unwrap().ends_with("/pool/projection"))
        .count();
    assert_eq!(projection_calls, 1);
}

#[test]
fn pool_manage_conflict_refreshes_revision_once_and_retries() {
    let url = worker_url();
    let host = host_with_managed_config(&url);
    *host.http_responses.lock().unwrap() = vec![
        json!({
            "status": 200,
            "headers": { "x-pool-revision": "6" },
            "body": json!({ "providers": [] }).to_string()
        }),
        json!({
            "status": 409,
            "headers": {},
            "body": json!({ "error": "revision_conflict", "revision": 9 }).to_string()
        }),
        http_ok(json!({ "revision": 9 })),
        http_ok(json!({ "ok": true, "data": null })),
        http_ok(json!({ "ok": true, "data": null })),
    ]
    .into();

    dispatch(
        &host,
        "pool_operation",
        json!({ "service": "service.sandboxes", "method": "list", "input": {} }),
    )
    .unwrap();
    dispatch(&host, "pool_operation", strategy_op("manual")).unwrap();
    dispatch(&host, "pool_operation", strategy_op("round_robin")).unwrap();

    let reqs = host.http_requests();
    assert_eq!(reqs.len(), 5);
    let attempt1: Value = serde_json::from_str(reqs[1]["body"].as_str().unwrap()).unwrap();
    assert_eq!(attempt1["expected_revision"], 6);
    assert_eq!(reqs[2]["method"], "GET");
    assert!(reqs[2]["url"].as_str().unwrap().ends_with("/pool/projection"));
    let attempt2: Value = serde_json::from_str(reqs[3]["body"].as_str().unwrap()).unwrap();
    assert_eq!(attempt2["expected_revision"], 9);
    assert_ne!(attempt1["operation_id"], attempt2["operation_id"]);
    let next: Value = serde_json::from_str(reqs[4]["body"].as_str().unwrap()).unwrap();
    assert_eq!(next["expected_revision"], 10);
}

#[test]
fn pool_manage_double_conflict_stops_after_one_retry_and_clears_cache() {
    let url = worker_url();
    let host = host_with_managed_config(&url);
    *host.http_responses.lock().unwrap() = vec![
        json!({
            "status": 200,
            "headers": { "x-pool-revision": "4" },
            "body": json!({ "providers": [] }).to_string()
        }),
        json!({ "status": 409, "headers": {}, "body": r#"{"error":"revision_conflict"}"# }),
        http_ok(json!({ "revision": 5 })),
        json!({ "status": 409, "headers": {}, "body": r#"{"error":"revision_conflict"}"# }),
    ]
    .into();

    dispatch(
        &host,
        "pool_operation",
        json!({ "service": "service.sandboxes", "method": "list", "input": {} }),
    )
    .unwrap();
    let err = dispatch(&host, "pool_operation", strategy_op("manual")).unwrap_err();
    assert_eq!(err.code, "pool_management");
    assert_eq!(host.http_requests().len(), 4);
    assert!(host.stored("runtime_cf", "pool_revision").is_none());
}

#[test]
fn worker_url_change_invalidates_cached_pool_revision() {
    let first_url = worker_url();
    let second_url = ["https:", "/", "/nacho-host-cf.other.workers.dev"].concat();
    let host = host_with_managed_config(&first_url);
    *host.http_responses.lock().unwrap() = vec![
        http_ok(json!({ "revision": 7 })),
        http_ok(json!({ "ok": true, "data": null })),
        http_ok(json!({ "revision": 2 })),
        http_ok(json!({ "ok": true, "data": null })),
    ]
    .into();

    dispatch(&host, "pool_operation", strategy_op("manual")).unwrap();
    let switched = managed_config(&second_url);
    host.store.lock().unwrap().insert(
        ("runtime_cf".to_owned(), "config".to_owned()),
        serde_json::to_value(switched).unwrap(),
    );
    dispatch(&host, "pool_operation", strategy_op("round_robin")).unwrap();

    let reqs = host.http_requests();
    assert_eq!(reqs.len(), 4);
    assert_eq!(reqs[2]["method"], "GET");
    assert_eq!(reqs[2]["url"], format!("{second_url}/pool/projection"));
    assert_eq!(reqs[3]["url"], format!("{second_url}/pool/manage"));
    let body: Value = serde_json::from_str(reqs[3]["body"].as_str().unwrap()).unwrap();
    assert_eq!(body["expected_revision"], 2);
}

#[test]
fn compute_status_and_changes_enforce_explicit_bounded_timeouts() {
    let host = with_config();
    *host.http_responses.lock().unwrap() = vec![
        http_ok(json!({
            "session_id": "s-bound",
            "runtime_id": "cloudflare",
            "state": "sleeping",
            "can_sleep": false,
            "can_pull_changes": true
        })),
        http_ok(json!({
            "files": {},
            "deleted_files": [],
            "status": { "is_repo": false, "branch": null, "files": [], "total_additions": 0, "total_deletions": 0 },
            "diffs": {}
        })),
    ]
    .into();

    let _ = dispatch(&host, "compute_status", json!({ "session_id": "s-bound" })).unwrap();
    let _ = dispatch(&host, "remote_git_status", json!({ "session_id": "s-bound" })).unwrap();

    let reqs = host.http_requests();
    assert_eq!(reqs.len(), 2);
    assert!(reqs[0]["url"].as_str().unwrap().ends_with("/sessions/s-bound/compute/status"));
    assert_eq!(reqs[0]["timeout_ms"], 6_000);
    assert!(
        reqs[1]["url"]
            .as_str()
            .unwrap()
            .ends_with("/sessions/s-bound/changes?view=status")
    );
    assert_eq!(reqs[1]["timeout_ms"], 10_000);
    assert_eq!(api::get_timeout_ms("https://w.test/sessions/a/compute/status?x=1"), Some(6_000));
    assert_eq!(api::get_timeout_ms("https://w.test/sessions/a/changes?x=1"), Some(10_000));
    assert_eq!(api::get_timeout_ms("https://w.test/pool/projection"), None);
}

#[test]
fn optional_pool_discovery_requires_device_enrollment() {
    let host = FakeHost::default();
    let mut cfg = managed_config(&worker_url());
    cfg.device_id = None;
    block_on(crate::store::put(&host, "runtime_cf", "config", &cfg)).unwrap();
    let request = json!({"require_enrollment":true,"service":"service.sandboxes","method":"list"});
    let error = dispatch(&host, "pool_operation", request).unwrap_err();
    assert_eq!(error.code, "cloudflare_unconfigured");
    assert!(host.http_requests().is_empty());
}

#[test]
fn remote_git_diff_requests_filtered_diff_view() {
    let host = with_config();
    host.http_responses.lock().unwrap().push_back(http_ok(json!({
        "source": "boat_vm",
        "diffs": {
            "src/a b.rs": { "path": "src/a b.rs", "additions": 2, "deletions": 1, "lines": [] }
        }
    })));
    let res = dispatch(
        &host,
        "remote_git_diff",
        json!({ "session_id": "s1", "path": "src/a b.rs" }),
    )
    .unwrap();
    assert_eq!(res["additions"], 2);
    let url = host.http_requests()[0]["url"].as_str().unwrap().to_owned();
    assert!(url.ends_with("/sessions/s1/changes?view=diff&path=src/a%20b.rs"));
}
