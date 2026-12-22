use super::*;

const PULL: &str = "runtime_cloudflare.profile_sync_pull";
const PUSH: &str = "runtime_cloudflare.profile_sync_push";
const ACCOUNT_RETRY: &str = "runtime_cloudflare.account_retry";
const TURN_RETRY: &str = "runtime_cloudflare.turn_retry";

fn event(host: &FakeHost, topic: &str, data: Value) {
    block_on(api::handle_event(host, topic, data)).unwrap();
}

fn watch_event(host: &FakeHost, key: &str, generation: u64, mut data: Value) {
    data["key"] = json!(key);
    data["generation"] = json!(generation);
    event(host, &format!("{}{}", topics::HTTP_WATCH_PREFIX, ID), data);
}

fn frame(host: &FakeHost, generation: u64, data: Value) {
    watch_event(
        host,
        "account",
        generation,
        json!({"kind":"message","data":data.to_string()}),
    );
}

fn timer(host: &FakeHost) -> Value {
    host.timers.lock().unwrap().last().unwrap().clone()
}

fn select(host: &FakeHost, id: &str, view: &str) {
    put(
        host,
        "ui_state",
        "studio",
        json!({"active_view":view,"selected_session_id":id}),
    );
}

fn running(host: &FakeHost, id: &str) {
    put(host, "runtime_threads", id, json!(RUNTIME_ID));
    put(
        host,
        "loop_status",
        id,
        json!({"running":true,"owner":"remote","step":0}),
    );
}

fn mounted() -> FakeHost {
    let host = enrolled();
    running(&host, "root");
    select(&host, "root", "chat");
    block_on(api::mount(&host)).unwrap();
    host
}

#[test]
fn account_frames_reconcile_activity_and_schedule_only_new_revisions() {
    let host = enrolled();
    put(
        &host,
        "runtime_cf",
        "sync_baseline:stable",
        json!({"device_id":"dev_test","hydrated":true,"last_pull_rev":7}),
    );
    put(&host, "runtime_threads", "root", json!(RUNTIME_ID));
    select(&host, "root", "chat");
    block_on(api::mount(&host)).unwrap();
    check_open(&host);
    let hello = json!({"type":"hello","rev":8,"active_sessions":["root"]});
    frame(&host, 99, hello.clone());
    assert!(host.stored("loop_status", "root").is_none());
    assert_eq!(timer(&host)["delay_ms"], 60_000);
    frame(&host, 1, hello);
    assert_eq!(
        host.stored("loop_status", "root").unwrap()["owner"],
        "remote"
    );
    assert_eq!(timer(&host)["topic"], PULL);
    assert_eq!(timer(&host)["delay_ms"], 100);
    assert_eq!(host.watches.lock().unwrap().len(), 2);
    frame(
        &host,
        1,
        json!({"type":"changed","rev":9,"session_id":"root","running":false}),
    );
    assert_eq!(
        host.stored("loop_status", "root").unwrap()["running"],
        false
    );
    assert_eq!(host.unwatches.lock().unwrap()[0]["generation"], 2);
    host.timers.lock().unwrap().clear();
    frame(&host, 1, json!({"type":"changed","rev":7}));
    assert!(host.timers.lock().unwrap().is_empty());
    frame(
        &host,
        1,
        json!({"type":"changed","rev":10,"session_id":"root","running":true}),
    );
    assert_eq!(timer(&host)["delay_ms"], 100);
    assert_eq!(host.watches.lock().unwrap().len(), 3);
    frame(
        &host,
        1,
        json!({"type":"hello","rev":11,"active_sessions":[]}),
    );
    assert_eq!(
        host.stored("loop_status", "root").unwrap()["running"],
        false
    );
}

#[test]
fn rejected_account_watch_falls_back_without_a_reconnect() {
    for mut close in [
        json!({"code":4001}),
        json!({"status":401}),
        json!({"status":403}),
        json!({"status":404}),
        json!({"status":426}),
    ] {
        let host = enrolled();
        block_on(api::mount(&host)).unwrap();
        host.timers.lock().unwrap().clear();
        close["kind"] = json!("closed");
        watch_event(&host, "account", 1, close);
        assert_eq!(host.timers.lock().unwrap().len(), 1);
        assert_eq!(timer(&host)["topic"], PULL);
        assert_eq!(timer(&host)["delay_ms"], 30_000);
        event(&host, ACCOUNT_RETRY, Value::Null);
        assert_eq!(host.watches.lock().unwrap().len(), 1);
    }
}

#[test]
fn transient_retries_back_off_and_discard_old_generations() {
    let host = enrolled();
    let mut config = host.config().unwrap();
    config.worker_url = "http://localhost:8080/".into();
    block_on(api::finish_sign_in(&host, config)).unwrap();
    assert_eq!(
        host.watches.lock().unwrap()[0]["url"],
        "ws://localhost:8080/sync/watch?after_rev=0"
    );
    for generation in 1..=9 {
        watch_event(
            &host,
            "account",
            generation,
            json!({"kind":"closed","error":"timeout"}),
        );
        assert_eq!(timer(&host)["topic"], ACCOUNT_RETRY);
        let delay = timer(&host)["delay_ms"].as_u64().unwrap();
        let minimum = (500 << (generation - 1)).min(20_000);
        assert!((minimum..=minimum + minimum / 2).contains(&delay));
        event(&host, ACCOUNT_RETRY, Value::Null);
        watch_event(
            &host,
            "account",
            generation,
            json!({"kind":"closed","code":4001}),
        );
    }
    assert_eq!(host.watches.lock().unwrap().len(), 10);
}

#[test]
fn push_ignores_streams_and_keeps_assignment_flush_separate() {
    let host = enrolled();
    for kind in [
        "stream",
        "exec_stream",
        "status",
        "stream_event",
        "sync_pull",
    ] {
        event(&host, topics::UI_UPDATED, json!({"kind":kind}));
    }
    assert!(host.timers.lock().unwrap().is_empty());
    put(&host, "runtime_threads", "s", json!("local"));
    event(&host, topics::UI_UPDATED, json!({"kind":"runtimes"}));
    assert_eq!(timer(&host)["delay_ms"], 2000);
    put(&host, "runtime_threads", "s", json!(RUNTIME_ID));
    event(&host, topics::UI_UPDATED, json!({"kind":"runtimes"}));
    let urgent = timer(&host);
    assert_eq!(urgent["delay_ms"], 100);
    assert_eq!(urgent["topic"], PUSH);
    event(&host, topics::UI_UPDATED, json!({"kind":"state"}));
    assert_ne!(urgent["timer_id"], timer(&host)["timer_id"]);
}

#[test]
fn selected_subagent_follows_root_but_forks_and_other_views_do_not() {
    let host = enrolled();
    for id in ["root", "fork"] {
        running(&host, id);
    }
    for (id, kind) in [("child", "subagent"), ("fork", "fork")] {
        put(
            &host,
            "sessions",
            id,
            json!({"id":id,"title":id,"kind":kind,"parent_session_id":"root"}),
        );
    }
    let navigate = |id, view| {
        select(&host, id, view);
        event(&host, topics::UI_UPDATED, json!({"kind":"state"}));
    };
    navigate("child", "chat");
    navigate("root", "chat");
    let req = host.watches.lock().unwrap()[0].clone();
    assert_eq!(req["key"], "turn");
    assert_eq!(req["transport"], "sse");
    assert_eq!(req["protocol"], "nacho-turn");
    assert_eq!(req["session_id"], "root");
    assert_eq!(
        req["url"],
        format!("{}/sessions/root/turn/stream", worker_url())
    );
    assert_eq!(req["headers"]["authorization"], "Bearer ndev_test");
    navigate("fork", "chat");
    assert_eq!(host.watches.lock().unwrap()[1]["session_id"], "fork");
    watch_event(&host, "turn", 1, json!({"kind":"closed","terminal":"done"}));
    assert!(host.replayed.lock().unwrap().is_empty());
    navigate("fork", "settings");
    assert_eq!(host.unwatches.lock().unwrap().len(), 2);
    put(&host, "runtime_threads", "root", json!("local"));
    navigate("root", "chat");
    assert_eq!(host.watches.lock().unwrap().len(), 2);
}

#[test]
fn terminal_turns_replay_even_without_a_pending_sequence_and_clear_drafts() {
    for terminal in ["done", "error", "idle"] {
        let host = mounted();
        put(
            &host,
            "loop_status",
            "root",
            json!({"running":true,"step":4,"session_id":"root"}),
        );
        put(&host, "loop_stream", "root", json!("text"));
        put(
            &host,
            "exec_stream",
            "root",
            json!({"call_id":"shell","text":"out"}),
        );
        watch_event(
            &host,
            "turn",
            2,
            json!({"kind":"closed","terminal":terminal}),
        );
        assert_eq!(*host.replayed.lock().unwrap(), ["root"]);
        assert_eq!(
            host.stored("loop_status", "root").unwrap()["running"],
            false
        );
        assert!(host.stored("loop_stream", "root").is_none());
        assert!(host.stored("exec_stream", "root").is_none());
        assert_eq!(host.emitted().last().unwrap(), topics::UI_UPDATED);
        assert!(host.appended_events.lock().unwrap().is_empty());
        assert_eq!(timer(&host)["topic"], PULL);
    }
}

#[test]
fn superseded_is_silent_and_terminal_or_account_updates_preserve_local_writers() {
    for close in [
        json!({"reason":"superseded","kind":"closed"}),
        json!({"terminal":"done","kind":"closed"}),
    ] {
        let host = mounted();
        *host.writer.lock().unwrap() = Some("root".into());
        let status = json!({"running":true,"step":9});
        put(&host, "loop_status", "root", status.clone());
        watch_event(&host, "turn", 2, close.clone());
        if close["reason"] == "superseded" {
            assert!(host.replayed.lock().unwrap().is_empty());
            assert!(host.emitted().is_empty());
        }
        frame(
            &host,
            1,
            json!({"type":"hello","rev":0,"active_sessions":["root"]}),
        );
        assert_eq!(host.stored("loop_status", "root"), Some(status));
        assert_eq!(host.watches.lock().unwrap().len(), 2);
    }
}

#[test]
fn turn_disconnect_retries_only_while_viewed_and_yields_to_racing_writer() {
    let host = mounted();
    watch_event(&host, "turn", 2, json!({"kind":"closed","status":502}));
    assert_eq!(timer(&host)["topic"], TURN_RETRY);
    assert!((500..=750).contains(&timer(&host)["delay_ms"].as_u64().unwrap()));
    event(&host, topics::UI_UPDATED, json!({"kind":"state"}));
    assert_eq!(host.watches.lock().unwrap().len(), 2);
    event(&host, TURN_RETRY, Value::Null);
    assert_eq!(host.watches.lock().unwrap().len(), 3);
    watch_event(&host, "turn", 3, json!({"kind":"closed"}));
    select(&host, "root", "settings");
    event(&host, TURN_RETRY, Value::Null);
    assert_eq!(host.watches.lock().unwrap().len(), 3);
    *host.racing_writer.lock().unwrap() = true;
    select(&host, "root", "chat");
    event(&host, topics::UI_UPDATED, json!({"kind":"state"}));
    assert!(host.stored("runtime_cf", "watch:turn").is_none());
}

#[test]
fn busy_run_and_resume_restore_remote_state_without_an_error_event() {
    for method in ["run_turn", "resume"] {
        let host = enrolled();
        select(&host, "busy", "chat");
        put(&host, "runtime_threads", "busy", json!(RUNTIME_ID));
        put(&host, "loop_pending_user", "busy", json!("draft"));
        host.http_responses
            .lock()
            .unwrap()
            .push_back(http(409, json!({"error":"turn_busy"})));
        let error = dispatch(&host, method, run_input("busy")).unwrap_err();
        assert_eq!(error.code, "turn_busy");
        assert_eq!(
            error.message,
            "Another turn is already running on this thread."
        );
        assert!(host.stored("loop_pending_user", "busy").is_none());
        let status = host.stored("loop_status", "busy").unwrap();
        assert_eq!(status["running"], true);
        assert_eq!(status["owner"], "remote");
        assert_eq!(host.watches.lock().unwrap()[0]["session_id"], "busy");
        assert!(host.appended_events.lock().unwrap().is_empty());
        assert!(
            host.trace
                .lock()
                .unwrap()
                .iter()
                .any(|(_, req)| req["value"]["starting_until_ms"].is_number())
        );
    }
}

#[test]
fn steer_posts_the_loop_request_with_authorization() {
    let host = with_http(json!({"queued":1}));
    let result = dispatch(
        &host,
        "steer",
        json!({"session_id":"s","content":"focus","visible":false}),
    )
    .unwrap();
    assert_eq!(result["queued"], 1);
    let req = &host.http_requests()[0];
    assert_eq!(req["method"], "POST");
    assert_eq!(
        req["url"],
        format!("{}/sessions/s/service/service.loop/steer", worker_url())
    );
    assert_eq!(req["headers"]["authorization"], "Bearer ndev_test");
    assert_eq!(body(&host, 0)["content"], "focus");
    assert_eq!(body(&host, 0)["visible"], false);
}

#[test]
fn followups_apply_caches_queue_and_read_never_posts() {
    let host = with_http(json!({
        "session_id": "s",
        "items": [{"id": "fu-1", "mode": "queue", "content": "next"}],
        "paused": false,
        "item_id": "fu-1"
    }));
    let applied = dispatch(
        &host,
        "followups_apply",
        json!({"session_id": "s", "op": {"op": "add", "mode": "queue", "content": "next"}}),
    )
    .unwrap();
    assert_eq!(applied["item_id"], "fu-1");
    let req = &host.http_requests()[0];
    assert_eq!(req["method"], "POST");
    assert_eq!(
        req["url"],
        format!(
            "{}/sessions/s/service/service.loop/followups_apply",
            worker_url()
        )
    );
    assert_eq!(req["headers"]["authorization"], "Bearer ndev_test");
    assert_eq!(body(&host, 0)["session_id"], "s");

    let read = dispatch(&host, "followups_read", json!({"session_id": "s"})).unwrap();
    assert_eq!(read["session_id"], "s");
    assert_eq!(read["items"][0]["id"], "fu-1");
    assert_eq!(host.http_requests().len(), 1);

    block_on(api::finish_turn_local(&host, "s"));
    let refresh = timer(&host);
    assert_eq!(refresh["topic"], crate::followups_cache::REFRESH);
    assert_eq!(host.http_requests().len(), 1);
    let list = json!({"session_id":"s","paused":true,"items":read["items"]});
    *host.http.lock().unwrap() = Some(json!({
        "status": 200, "headers": {}, "body": list.to_string()
    }));
    event(
        &host,
        crate::followups_cache::REFRESH,
        refresh["payload"].clone(),
    );
    let retained = dispatch(&host, "followups_read", json!({"session_id": "s"})).unwrap();
    assert_eq!(retained, list);
    assert_eq!(host.http_requests().len(), 2);
    assert!(host.trace.lock().unwrap().iter().any(|(topic, data)| {
        topic == topics::UI_UPDATED && data["action"] == "followups" && data["session_id"] == "s"
    }));
}

#[test]
fn sync_refreshes_cached_followups_in_background() {
    let host = with_http(json!({
        "session_id": "s",
        "items": [{"id": "fu-1", "mode": "queue", "content": "next"}],
        "paused": false,
        "item_id": "fu-1"
    }));
    dispatch(
        &host,
        "followups_apply",
        json!({"session_id": "s", "op": {"op": "add", "mode": "queue", "content": "next"}}),
    )
    .unwrap();
    *host.http.lock().unwrap() = Some(json!({
        "status": 200,
        "headers": {},
        "body": json!({"session_id": "s", "items": [], "paused": false}).to_string()
    }));
    let config = host.config().unwrap();
    block_on(crate::followups_cache::refresh_cached(&host, &config));
    assert!(host.trace.lock().unwrap().iter().any(|(topic, data)| {
        topic == topics::UI_UPDATED && data["action"] == "followups"
    }));
    let read = dispatch(&host, "followups_read", json!({"session_id": "s"})).unwrap();
    assert_eq!(read["items"], json!([]));
    let requests = host.http_requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[1]["url"],
        format!(
            "{}/sessions/s/service/service.loop/followups_read",
            worker_url()
        )
    );
}

#[test]
fn stream_and_startup_grace_prevent_orphan_probes() {
    let host = with_http(json!({"session_id":"grace","running":false,"step":0}));
    let probe = || {
        dispatch(&host, "turn_status", json!({"session_id":"grace"})).unwrap()["running"].clone()
    };
    put(
        &host,
        "loop_status",
        "grace",
        json!({"running":true,"starting_until_ms":crate::release::now_ms()+15000}),
    );
    assert_eq!(probe(), true);
    put(
        &host,
        "loop_status",
        "grace",
        json!({"running":true,"starting_until_ms":1}),
    );
    *host.writer.lock().unwrap() = Some("grace".into());
    assert_eq!(probe(), true);
    assert!(host.http_requests().is_empty());
    *host.writer.lock().unwrap() = None;
    assert_eq!(probe(), false);
    assert_eq!(host.http_requests().len(), 1);
}

#[test]
fn pull_publishes_threads_and_revision_before_attachment_replay_and_plugins() {
    let host = enrolled();
    select(&host, "new", "chat");
    let thread = json!({"session_id":"new","title":"Seed","title_source":"seed",
        "kind":"thread","runtime_id":RUNTIME_ID,"created_at_ms":0,"updated_at_ms":1,
        "archived":false,"deleted":false,"last_seq":4,"model_json":null,"project_id":null,
        "parent_session_id":null,"forked_from_seq":null,"rev":1});
    let config = json!([
        {"collection":"plugins","item_key":"plugin_repos.installed","value_json":json!({"a":{"version":"1"}}).to_string()},
        {"collection":"ui_prefs","item_key":"theme_mode","value_json":json!("dark").to_string()}
    ]);
    host.http_responses.lock().unwrap().push_back(reply(json!({
        "rev":4,"config_items":config,"threads":[thread],"active_sessions":["new"]
    })));
    dispatch(&host, "sync_now", Value::Null).unwrap();
    let trace = host.trace.lock().unwrap();
    let index = |name: &str| trace.iter().position(|(method, _)| method == name).unwrap();
    let revision = trace
        .iter()
        .position(|(_, req)| req["value"]["last_pull_rev"] == 4)
        .unwrap();
    for ns in ["ui_state", "runtime_threads", "loop_status"] {
        assert!(
            trace[..revision]
                .iter()
                .any(|(_, req)| req["namespace"] == ns)
        );
    }
    let published = index(topics::UI_UPDATED);
    assert_eq!(
        trace[published].1,
        json!({"kind":"sync_pull","id":RUNTIME_ID})
    );
    assert!(revision < published && published < index("watch"));
    assert!(index("watch") < index("replay_session"));
    assert!(!trace.iter().any(|(method, _)| method == "refresh_repos"));
    drop(trace);
    block_on(api::handle_event(
        &host,
        "runtime_cloudflare.profile_sync_reconcile",
        Value::Null,
    ))
    .unwrap();
    let trace = host.trace.lock().unwrap();
    let index = |name: &str| trace.iter().position(|(method, _)| method == name).unwrap();
    assert!(index("replay_session") < index("refresh_repos"));
}

#[test]
fn unmount_and_sign_out_stop_both_generations() {
    for sign_out in [false, true] {
        let host = mounted();
        if sign_out {
            dispatch(&host, "sign_out", Value::Null).unwrap();
        } else {
            block_on(api::unmount(&host)).unwrap();
        }
        assert_eq!(
            *host.unwatches.lock().unwrap(),
            [
                json!({"key":"account","generation":1}),
                json!({"key":"turn","generation":2})
            ]
        );
        assert!(host.stored("runtime_cf", "watch:turn").is_none());
        assert!(host.stored("runtime_cf", "watch:account").is_none());
    }
}

fn check_open(host: &FakeHost) {
    let req = host.watches.lock().unwrap()[0].clone();
    assert_eq!(req["key"], "account");
    assert_eq!(req["transport"], "websocket");
    assert_eq!(
        req["url"],
        format!(
            "{}/sync/watch?after_rev=7",
            worker_url().replacen("https", "wss", 1)
        )
    );
    assert_eq!(req["headers"]["authorization"], "Bearer ndev_test");
    watch_event(host, "account", 1, json!({"kind":"open","status":101}));
    assert_eq!(timer(host)["delay_ms"], 60_000);
}

#[test]
fn passive_snapshots_survive_navigation_and_remount_without_an_orphan_probe() {
    let host = mounted();
    let snapshot = json!({"session_id":"root","running":true,"step":6,"detail":"Thinking"});
    put(&host, "loop_status", "root", snapshot.clone());
    let status = dispatch(&host, "turn_status", json!({"session_id":"root"})).unwrap();
    assert_eq!(status["step"], 6);
    assert!(host.http_requests().is_empty());
    select(&host, "root", "settings");
    event(&host, topics::UI_UPDATED, json!({"kind":"state"}));
    assert_eq!(
        host.stored("loop_status", "root").unwrap()["owner"],
        "remote"
    );
    select(&host, "root", "chat");
    event(&host, topics::UI_UPDATED, json!({"kind":"state"}));
    assert_eq!(host.watches.lock().unwrap().len(), 3);
    put(&host, "loop_status", "root", snapshot);
    block_on(api::unmount(&host)).unwrap();
    block_on(api::mount(&host)).unwrap();
    assert_eq!(host.watches.lock().unwrap().len(), 5);
    assert_eq!(host.stored("loop_status", "root").unwrap()["step"], 6);
}

#[test]
fn caught_up_stream_and_passive_watch_skip_redundant_post_turn_replay() {
    let host = mounted();
    watch_event(
        &host,
        "turn",
        2,
        json!({"kind":"closed","terminal":"done","caught_up":true}),
    );
    assert!(host.replayed.lock().unwrap().is_empty());
    assert_eq!(
        host.stored("loop_status", "root").unwrap()["running"],
        false
    );

    let host = enrolled();
    let done = json!({
        "type": "done",
        "turn": TurnRes {
            session_id: "s1".into(),
            turn_id: 1,
            step: 1,
            phase: nacho_contracts::agent::LoopPhase::Completed {
                answer: "ok".into(),
            },
            steps_executed: 1,
        }
    });
    host.http_responses.lock().unwrap().push_back(json!({
        "status": 200,
        "headers": { "x-nacho-replay-caught-up": "1" },
        "body": format!("data: {done}\n\n")
    }));
    dispatch(&host, "run_turn", run_input("s1")).unwrap();
    assert!(host.replayed.lock().unwrap().is_empty());
}

fn watch_release(seq: u64) -> crate::release::Release {
    crate::release::Release {
        worker_api: 6,
        min_api: 6,
        max_api: 6,
        do_schema: 1,
        tag: crate::release::default_channel(),
        sequence: seq,
        git_sha: format!("{seq:040x}"),
        build_id: format!("build-{seq}"),
    }
}

fn cloud_watch_host() -> FakeHost {
    let host = enrolled();
    let mut cfg = host.config().unwrap();
    cfg.observe(crate::release::Observation {
        capabilities: vec!["cloud_updates_v1".into()],
        worker_api: 6,
        release: Some(watch_release(1)),
        observed_at_ms: crate::release::now_ms(),
        highest_sequence: 1,
        manifest_digest: None,
    });
    put(&host, "runtime_cf", "config", json!(cfg));
    host
}

fn seed_update_cache(host: &FakeHost) {
    let cfg = host.config().unwrap();
    let key = "update_list:service.update_provider.test";
    put(
        host,
        "runtime_cf",
        key,
        json!({
            "at": 123,
            "scope": [cfg.worker_url, cfg.account_id, cfg.channel],
            "items": [{"id": "demo"}]
        }),
    );
}

fn assert_pool_refresh_events(host: &FakeHost) {
    let emitted = host.emitted();
    for topic in [topics::UPDATES_CHANGED, topics::UI_UPDATED] {
        assert!(emitted.contains(&topic.to_owned()), "{emitted:?}");
    }
    let trace = host.trace.lock().unwrap();
    assert!(trace.iter().any(|(topic, data)| {
        topic == topics::UI_UPDATED && data["pool_changed"] == true
    }));
    drop(trace);
    let slot = dispatch(host, "render_ui", json!({"slot": "sidebar_footer"})).unwrap();
    assert!(slot.is_null());
}

fn lease_watch_state(device_name: &str) -> Value {
    let now = crate::release::now_ms();
    json!({
        "active": {
            "lease_id": 3,
            "device_id": "dev-abc",
            "device_name": device_name,
            "target_build_id": "build-2",
            "target_sequence": 2,
            "acquired_at_ms": now,
            "expires_at_ms": now + 60_000
        },
        "last_rollout": null,
        "highest_sequence": 1
    })
}

fn session_meta_value(id: &str, kind: &str, parent: Option<&str>) -> Value {
    json!({
        "id": id,
        "title": id,
        "title_source": "seed",
        "kind": kind,
        "parent_session_id": parent,
        "forked_from_seq": null,
        "archived": false,
        "created_at_ms": 1,
        "updated_at_ms": 1
    })
}

#[test]
fn pool_changed_frame_refreshes_lease_and_invalidates_update_cache() {
    let host = cloud_watch_host();
    seed_update_cache(&host);
    block_on(api::mount(&host)).unwrap();
    host.http_responses
        .lock()
        .unwrap()
        .push_back(reply(lease_watch_state("Workstation")));
    host.emitted.lock().unwrap().clear();
    frame(&host, 1, json!({"type": "pool_changed"}));
    let cache = host
        .stored("runtime_cf", "update_list:service.update_provider.test")
        .unwrap();
    assert!(cache["at"].is_null(), "{cache}");
    let lease = host.stored("runtime_cf", "worker_deploy_lease").unwrap();
    assert_eq!(lease["active"]["device_name"], "Workstation");
    let requests = host.http_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["method"], "GET");
    assert!(
        requests[0]["url"]
            .as_str()
            .unwrap()
            .ends_with("/pool/deploy-lease")
    );
    assert_pool_refresh_events(&host);
}

#[test]
fn reconnect_open_refreshes_lease_and_invalidates_update_cache() {
    let host = cloud_watch_host();
    seed_update_cache(&host);
    block_on(api::mount(&host)).unwrap();
    watch_event(
        &host,
        "account",
        1,
        json!({"kind": "closed", "error": "timeout"}),
    );
    event(&host, ACCOUNT_RETRY, Value::Null);
    host.http_responses
        .lock()
        .unwrap()
        .push_back(reply(lease_watch_state("Workstation")));
    host.emitted.lock().unwrap().clear();
    watch_event(
        &host,
        "account",
        2,
        json!({"kind": "open", "status": 101}),
    );
    let cache = host
        .stored("runtime_cf", "update_list:service.update_provider.test")
        .unwrap();
    assert!(cache["at"].is_null(), "{cache}");
    let lease = host.stored("runtime_cf", "worker_deploy_lease").unwrap();
    assert_eq!(lease["active"]["device_name"], "Workstation");
    let requests = host.http_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["method"], "GET");
    assert!(
        requests[0]["url"]
            .as_str()
            .unwrap()
            .ends_with("/pool/deploy-lease")
    );
    assert_pool_refresh_events(&host);
}

#[test]
fn passive_root_watch_attaches_for_active_descendant_and_preserves_statuses() {
    let host = enrolled();
    let root = "passive-root";
    let child = "passive-child";
    put(&host, "sessions", root, session_meta_value(root, "thread", None));
    put(
        &host,
        "sessions",
        child,
        session_meta_value(child, "subagent", Some(root)),
    );
    put(&host, "runtime_threads", root, json!(RUNTIME_ID));
    put(&host, "runtime_threads", child, json!(RUNTIME_ID));
    select(&host, root, "chat");
    block_on(api::mount(&host)).unwrap();
    watch_event(&host, "account", 1, json!({"kind":"open","status":101}));
    frame(
        &host,
        1,
        json!({"type":"hello","rev":8,"active_sessions":[child]}),
    );
    assert_eq!(host.stored("loop_status", child).unwrap()["running"], true);
    assert_eq!(host.stored("loop_status", child).unwrap()["owner"], "remote");
    assert!(host.stored("loop_status", root).is_none());
    let watch = host
        .watches
        .lock()
        .unwrap()
        .iter()
        .find(|watch| watch["key"] == "turn")
        .cloned()
        .unwrap();
    assert_eq!(watch["session_id"], root);
    assert_eq!(
        watch["url"],
        format!("{}/sessions/{root}/turn/stream", worker_url())
    );
    frame(
        &host,
        1,
        json!({"type":"hello","rev":9,"active_sessions":[]}),
    );
    assert_eq!(host.stored("loop_status", child).unwrap()["running"], false);
}

#[test]
fn replay_deduplicates_child_family_through_root_events_url_and_cursor_key() {
    let host = enrolled();
    let threads = vec![
        json!({"session_id":"root","title":"Root","title_source":"seed","kind":"thread",
            "parent_session_id":null,"forked_from_seq":null,"runtime_id":RUNTIME_ID,
            "created_at_ms":0,"updated_at_ms":2,"last_seq":2,"archived":false,"deleted":false,
            "model_json":null,"project_id":null}),
        json!({"session_id":"child","title":"Child","title_source":"seed","kind":"subagent",
            "parent_session_id":"root","forked_from_seq":null,"runtime_id":RUNTIME_ID,
            "created_at_ms":0,"updated_at_ms":1,"last_seq":3,"archived":false,"deleted":false,
            "model_json":null,"project_id":null}),
    ];
    host.http_responses
        .lock()
        .unwrap()
        .push_back(reply(json!({"rev":2,"config_items":[],"threads":threads})));
    dispatch(&host, "sync_now", Value::Null).unwrap();
    assert_eq!(*host.replayed.lock().unwrap(), ["root"]);
    let trace = host.trace.lock().unwrap();
    let replay = trace
        .iter()
        .find(|(method, _)| method == "replay_session")
        .unwrap()
        .1
        .clone();
    assert_eq!(replay["session_id"], "root");
    assert_eq!(
        replay["url"],
        format!("{}/sessions/root/events", worker_url())
    );

    let host = enrolled();
    let root_events = format!("{}/sessions/root/events", worker_url());
    put(
        &host,
        "remote_event_cursor",
        &json!([root_events, "root"]).to_string(),
        json!(2),
    );
    put(
        &host,
        "remote_event_cursor",
        &json!([root_events, "child"]).to_string(),
        json!(3),
    );
    let threads = vec![
        json!({"session_id":"root","title":"Root","title_source":"seed","kind":"thread",
            "parent_session_id":null,"forked_from_seq":null,"runtime_id":RUNTIME_ID,
            "created_at_ms":0,"updated_at_ms":2,"last_seq":2,"archived":false,"deleted":false,
            "model_json":null,"project_id":null}),
        json!({"session_id":"child","title":"Child","title_source":"seed","kind":"subagent",
            "parent_session_id":"root","forked_from_seq":null,"runtime_id":RUNTIME_ID,
            "created_at_ms":0,"updated_at_ms":1,"last_seq":3,"archived":false,"deleted":false,
            "model_json":null,"project_id":null}),
    ];
    host.http_responses
        .lock()
        .unwrap()
        .push_back(reply(json!({"rev":2,"config_items":[],"threads":threads})));
    dispatch(&host, "sync_now", Value::Null).unwrap();
    assert!(host.replayed.lock().unwrap().is_empty());
}

fn install_child_family(host: &FakeHost) {
    put(host, "sessions", "root", session_meta_value("root", "thread", None));
    put(
        host,
        "sessions",
        "child",
        session_meta_value("child", "subagent", Some("root")),
    );
}

#[test]
fn child_follow_up_uses_root_session_url() {
    let host = with_http(turn_body("child"));
    install_child_family(&host);
    let value = dispatch(&host, "run_turn", run_input("child")).expect("turn");
    assert_eq!(value["session_id"], "child");
    let requests = host.http_requests();
    let post = requests.iter().find(|r| r["method"] == "POST").unwrap();
    assert_eq!(
        post["url"],
        format!("{}/sessions/root/turn/stream", worker_url())
    );
    assert!(post["body"].as_str().unwrap().contains("\"child\""));
}

#[test]
fn child_status_probes_root_session_with_child_query() {
    let host = with_config();
    put(
        &host,
        "sessions",
        "root-status",
        json!({"id":"root-status","title":"Root","kind":"thread","parent_session_id":null,"archived":false,"created_at_ms":1,"updated_at_ms":1}),
    );
    put(
        &host,
        "sessions",
        "child-status",
        json!({"id":"child-status","title":"Child","kind":"subagent","parent_session_id":"root-status","archived":false,"created_at_ms":2,"updated_at_ms":2}),
    );
    put(
        &host,
        "loop_status",
        "child-status",
        json!({"running":true,"external":true,"step":0,"detail":"child"}),
    );
    *host.http.lock().unwrap() = Some(json!({
        "status": 200,
        "headers": {},
        "body": json!({"session_id":"child-status","running":false,"step":0,"detail":null}).to_string()
    }));
    dispatch(&host, "turn_status", json!({"session_id":"child-status"})).unwrap();
    assert_eq!(
        host.http_requests()[0]["url"],
        format!("{}/sessions/root-status/turn/status?child=child-status", worker_url())
    );
}

#[test]
fn child_cancel_routes_once_through_the_root_session_loop() {
    let host = with_http(Value::Null);
    install_child_family(&host);
    dispatch(&host, "cancel_turn", json!({"session_id":"child"})).unwrap();
    let requests = host.http_requests();
    assert!(
        requests.iter().any(|req| req["url"]
            == format!(
                "{}/sessions/root/service/service.loop/cancel_turn",
                worker_url()
            ))
    );
    assert_eq!(requests.len(), 1);
}
