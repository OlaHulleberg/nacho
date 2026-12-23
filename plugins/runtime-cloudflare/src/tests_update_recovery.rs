use super::*;

fn queue_check(host: &FakeHost, observed: u64) {
    let (sums, index) = signed_bundle(2);
    *host.http_responses.lock().unwrap() = [
        http_ok(health_body(observed)),
        http_ok(sums),
        http_ok(json!({})),
        http_ok(index),
    ]
    .into();
}

fn worker_item(host: &FakeHost) -> Value {
    let list = crate::managed::dispatch(host, "list", json!({"cached_only":true}));
    block_on(list).unwrap()[0].clone()
}

#[test]
fn an_interrupted_update_does_not_block_a_fresh_health_check() {
    let host = with_shell(vec![shell_ok("")]);
    set_config(&host, cloud_config());
    block_on(crate::update::mark_updating(&host));
    let item = worker_item(&host);
    assert_eq!(item["status"], "failed", "{item}");
    assert!(item["message"].as_str().unwrap().contains("interrupted"));

    queue_check(&host, 2);
    let result = block_on(crate::managed::dispatch(
        &host,
        "check",
        json!({"id":"worker","background":true}),
    ))
    .unwrap();
    assert_eq!(result["outcome"], "up_to_date", "{result}");
    assert_eq!(worker_item(&host)["current_build_id"], "build-2");
    assert_eq!(worker_item(&host)["status"], "current");
    assert!(finish_requests(&host).is_empty());
}

fn run_lease_case(extra: Vec<Value>, deploy: Value, background: bool) -> (FakeHost, Value) {
    let (sums, index, archive) = lease_bundle();
    let host = with_shell(vec![
        identity_response(),
        shell_ok(""),
        shell_ok("1.2.0"),
        deploy,
    ]);
    set_config(&host, cloud_config());
    let mut responses = update_prefix(&sums, &index, &archive);
    responses.extend(extra);
    *host.http_responses.lock().unwrap() = responses.into();
    let result = block_on(crate::managed::dispatch(
        &host,
        "apply",
        json!({"id":"worker","background":background}),
    ))
    .unwrap();
    (host, result)
}

#[test]
fn a_failed_deploy_is_not_a_missing_device() {
    let mut failed = shell_ok("");
    failed["exit_code"] = json!(1);
    failed["stderr"] = json!("sensitive CLI detail");
    let (host, result) = run_lease_case(
        vec![
            lease_acquire_response(),
            http_ok(health_body(1)),
            lease_finish_response("deploy_failed"),
        ],
        failed,
        true,
    );
    assert_eq!(finish_requests(&host)[1]["outcome"], "deploy_failed");
    assert_eq!(result["outcome"], "failed", "{result}");
    let item = worker_item(&host);
    assert_eq!(item["status"], "failed");
    assert!(
        item["message"]
            .as_str()
            .unwrap()
            .contains("deployment failed")
    );
    assert!(!item.to_string().contains("sensitive CLI detail"));
}

#[test]
fn already_current_requires_health_to_match_the_signed_release() {
    for seq in [1, 2] {
        let (host, result) = run_lease_case(
            vec![
                http_ok(json!({"status":"already_current"})),
                http_ok(health_body(seq)),
            ],
            shell_ok(""),
            true,
        );
        let expected = if seq == 2 { "up_to_date" } else { "failed" };
        assert_eq!(result["outcome"], expected, "{result}");
        assert_eq!(host.shell_requests().len(), 3);
        assert_eq!(finish_requests(&host).len(), 1);
        assert_eq!(
            worker_item(&host)["status"],
            if seq == 2 { "current" } else { "failed" }
        );
    }
}

#[test]
fn live_update_excludes_checks_and_applies_until_its_call_lease_drops() {
    let host = with_shell(vec![identity_response()]);
    set_config(&host, cloud_config());
    *host.pause_http.lock().unwrap() = true;
    let mut task = Box::pin(crate::update::run_update_worker(&host, false));
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(task.as_mut().poll(&mut cx).is_pending());
    assert_eq!(worker_item(&host)["status"], "updating");
    for method in ["check", "apply"] {
        let result = block_on(crate::managed::dispatch(
            &host,
            method,
            json!({"id":"worker"}),
        ))
        .unwrap();
        assert_eq!(result["outcome"], "deferred_busy", "{result}");
    }
    drop(task);
    let claim = host
        .trace
        .lock()
        .unwrap()
        .iter()
        .find(|(method, input)| method == "kv_compare_put" && input["ephemeral"] == true)
        .unwrap()
        .1
        .clone();
    assert_eq!(
        claim["lease"]["on_drop"],
        crate::manifest::CLEAR_UPDATE_NOTICE_TOPIC
    );
    host.kv_delete(claim).unwrap();
    block_on(crate::update::handle_clear_notice(&host)).unwrap();
    assert_eq!(worker_item(&host)["status"], "failed");
    assert_worker_status(&host, "update failed", "danger");
}

#[test]
fn verified_health_supersedes_a_cached_lease_only_for_its_target() {
    let host = with_shell(vec![shell_ok("")]);
    set_config(&host, cloud_config());
    let lease = lease_state("Other desktop", crate::release::now_ms() + 60_000);
    block_on(crate::rollout::save_deploy_lease(
        &host,
        &decode(lease).unwrap(),
    ))
    .unwrap();
    let item = worker_item(&host);
    assert_eq!(item["status"], "updating");
    assert_eq!(item["can_apply"], false);
    assert!(item["message"].as_str().unwrap().contains("Other desktop"));
    queue_check(&host, 2);
    assert!(block_on(crate::update::check_worker(&host)).unwrap().ok);
    assert_eq!(worker_item(&host)["status"], "current");
    assert!(finish_requests(&host).is_empty());
}

#[test]
fn explicit_retry_requests_interactive_lease_but_still_defers_while_busy() {
    let host = with_config();
    *host.active_work.lock().unwrap() = 1;
    let result = block_on(crate::managed::dispatch(
        &host,
        "apply",
        json!({"id":"worker","background":false}),
    ))
    .unwrap();
    assert_eq!(result["outcome"], "deferred_busy");
    assert!(host.shell_requests().is_empty());

    let (host, result) = run_lease_case(
        vec![
            lease_acquire_response(),
            http_ok(health_body(2)),
            lease_finish_response("verified"),
        ],
        shell_ok(""),
        false,
    );
    assert_eq!(result["outcome"], "applied");
    assert_eq!(finish_requests(&host)[0]["interactive"], true);
    assert_eq!(worker_item(&host)["current_build_id"], "build-2");
}

#[test]
fn verification_failures_are_actionable_and_absent_deploy_devices_are_skipped() {
    let mut failure = shell_ok("");
    failure["exit_code"] = json!(1);
    let host = with_shell(vec![failure.clone()]);
    set_config(&host, cloud_config());
    queue_check(&host, 1);
    let request = json!({"id":"worker","background":true});
    let result = block_on(crate::managed::dispatch(&host, "check", request.clone())).unwrap();
    assert_eq!(result["outcome"], "failed");
    assert!(
        worker_item(&host)["message"]
            .as_str()
            .unwrap()
            .contains("signature verification failed")
    );
    assert!(finish_requests(&host).is_empty());

    failure["exit_code"] = json!(127);
    let other = with_shell(vec![failure]);
    set_config(&other, cloud_config());
    let result = block_on(crate::managed::dispatch(&other, "apply", request)).unwrap();
    assert_eq!(result["outcome"], "skipped");
    assert_eq!(
        worker_item(&other)["message"],
        crate::update::MISSING_CLI_MESSAGE
    );
    assert_eq!(other.config().unwrap().available, Some(release(2)));
}
