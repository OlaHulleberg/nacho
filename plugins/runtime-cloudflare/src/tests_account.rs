use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};

fn http(status: u16, value: Value) -> Value {
    json!({"body":value.to_string(),"status":status,"headers":{}})
}

fn reply(value: Value) -> Value {
    http(200, value)
}

fn worker(r2: bool) -> Value {
    let mut bindings = vec![json!({"name":"NACHO_SESSION","class_name":"NachoSessionDo"})];
    if r2 {
        bindings.push(json!({"name":"NACHO_STORAGE","bucket_name":"nacho-storage"}));
    }
    shell_ok(
        &json!({"name":"nacho-host-cf","worker_url":worker_url(),"bindings":bindings}).to_string(),
    )
}

fn probe() -> Value {
    http(400, json!({"error":"invalid_request"}))
}

fn live() -> Value {
    reply(json!({"ok":true,"worker_api":6,"capabilities":["account_sync_v1"]}))
}

fn device() -> Value {
    reply(json!({"device_token":"ndev_laptop","device_id":"dev_laptop","rev":99}))
}

fn changes(rev: u64, items: Value) -> Value {
    reply(json!({"rev":rev,"config_items":items,"threads":[]}))
}

fn put(host: &FakeHost, ns: &str, key: &str, value: Value) {
    block_on(crate::store::put(host, ns, key, &value)).unwrap();
}

fn body(host: &FakeHost, i: usize) -> Value {
    serde_json::from_str(host.http_requests()[i]["body"].as_str().unwrap()).unwrap()
}

#[test]
fn account_detection_is_read_only_and_requires_an_explicit_404() {
    let host = with_shell(vec![identity_response(), shell_err("404 Not Found")]);
    assert_eq!(
        dispatch(&host, "discover_account", Value::Null).unwrap()["status"],
        "NewAccount"
    );
    let host = with_shell(vec![identity_response(), worker(true)]);
    host.http_responses.lock().unwrap().push_back(probe());
    let result = dispatch(&host, "check_account", json!({})).unwrap();
    assert_eq!(result["status"], "ExistingAccount");
    assert_eq!(result["needs_upgrade"], false);
    for (response, kind) in [
        (shell_err("403 Forbidden"), "permission"),
        (shell_err("401 Unauthorized"), "auth"),
        (shell_err("connection timed out"), "network"),
        (shell_err("DNS not found"), "network"),
        (shell_err("network failure 404"), "network"),
        (worker(true), "foreign_worker"),
    ] {
        let host = with_shell(vec![identity_response(), response]);
        host.http_responses
            .lock()
            .unwrap()
            .push_back(reply(json!({"ok":true,"worker_api":6})));
        let result = dispatch(&host, "discover_account", json!({})).unwrap();
        assert_eq!(result["kind"], kind, "{result}");
        assert_eq!(result["no_changes_made"], true);
        assert!(
            result["message"]
                .as_str()
                .unwrap()
                .ends_with("No changes were made.")
        );
        assert_eq!(host.shell_requests().len(), 2);
        assert!(host.shell_requests()[1].command.contains("cf workers get"));
    }
}

#[test]
fn reconnect_uses_anonymous_discovery_then_the_new_device_token() {
    let host = with_shell(vec![identity_response(), worker(true), shell_ok("")]);
    let saved = CloudflareConfig {
        api_token: Some("old-token".into()),
        device_id: None,
        ..config()
    };
    put(&host, "runtime_cf", "config", json!(saved));
    block_on(api::mount(&host)).unwrap();
    *host.http_responses.lock().unwrap() =
        [probe(), device(), live(), changes(0, json!([]))].into();
    assert!(ui_action(&host, "enroll_existing_account").ok);
    let requests = host.http_requests();
    for request in &requests[..2] {
        assert!(request["url"].as_str().unwrap().ends_with("/sync/enroll"));
        assert!(request["headers"].get("authorization").is_none());
    }
    assert_eq!(body(&host, 0), json!({}));
    assert_eq!(
        requests[2]["headers"]["authorization"],
        "Bearer ndev_laptop"
    );
    assert!(host.config().unwrap().enrolled());
    assert_eq!(
        host.last_registered().target.readiness,
        RuntimeReadiness::Ready
    );
}

#[test]
fn preview_deploy_offers_reconnect_and_confirm_deploy_reuses_existing_after_sign_out() {
    let preview_host = with_shell(vec![identity_response(), worker(true)]);
    preview_host.http_responses.lock().unwrap().push_back(probe());
    assert!(ui_action(&preview_host, "preview_deploy").ok);
    let plan = preview_host
        .last_registered()
        .target
        .deploy_plan
        .expect("reconnect plan");
    assert_eq!(plan.confirm_action, "reconnect_existing");
    assert_eq!(plan.confirm_label, "Reconnect & sync this device");
    assert!(plan.summary.contains("Reuses your existing Nacho Worker"));

    let reconnect_host = with_config();
    assert!(ui_action(&reconnect_host, "sign_out").ok);
    assert!(reconnect_host.config().is_none());
    *reconnect_host.shell_responses.lock().unwrap() =
        vec![identity_response(), worker(true), shell_ok("")].into();
    *reconnect_host.http_responses.lock().unwrap() =
        [probe(), device(), live(), changes(4, json!([]))].into();
    assert!(ui_action(&reconnect_host, "confirm_deploy").ok);
    assert!(reconnect_host.config().unwrap().enrolled());
    assert_eq!(
        reconnect_host.last_registered().target.readiness,
        RuntimeReadiness::Ready
    );
    assert!(
        reconnect_host
            .shell_requests()
            .iter()
            .all(|req| !req.command.contains("cf deploy"))
    );
}

#[test]
fn discovery_requires_the_session_binding_and_an_enrollment_endpoint() {
    let foreign =
        shell_ok(&json!({"name":"nacho-host-cf","url":worker_url(),"bindings":[]}).to_string());
    for (metadata, response) in [
        (foreign, probe()),
        (worker(true), http(401, json!({"error":"unauthorized"}))),
    ] {
        let host = with_shell(vec![identity_response(), metadata]);
        host.http_responses.lock().unwrap().push_back(response);
        let result = dispatch(&host, "discover_account", json!({})).unwrap();
        assert_eq!(result["kind"], "foreign_worker");
        assert_eq!(host.shell_requests().len(), 2);
        assert!(host.config().is_none());
    }
}

#[test]
fn enroll_r2_sends_only_the_hash_to_storage_and_hydrates_at_zero() {
    let host = with_shell(vec![identity_response(), worker(true), shell_ok("")]);
    *host.http_responses.lock().unwrap() =
        [probe(), device(), live(), changes(10, json!([]))].into();
    let result = dispatch(
        &host,
        "enroll_existing_account",
        json!({"device_name":"Book"}),
    )
    .unwrap();
    assert_eq!(result["deployment_id"], "a".repeat(32));
    assert_eq!(result["sync"]["last_pull_rev"], 10);
    let proof = &host.shell_requests()[2];
    let enroll = body(&host, 1);
    let nonce = enroll["nonce"].as_str().unwrap();
    assert!(proof.command.contains(&format!(
        "nacho/enroll/{}",
        enroll["challenge_id"].as_str().unwrap()
    )));
    let stdin = proof.stdin.as_ref().unwrap();
    assert!(!stdin.contains(nonce));
    assert!(stdin.contains(&hex_lower(Sha256::digest(nonce))));
    assert_eq!(
        host.config().unwrap().api_token.as_deref(),
        Some("ndev_laptop")
    );
    assert!(
        host.http_requests()[3]["url"]
            .as_str()
            .unwrap()
            .ends_with("after_rev=0")
    );
    assert_eq!(host.default_runtime().as_deref(), Some(RUNTIME_ID));
}

#[test]
fn bootstrap_uses_stdin_and_is_removed_on_failure() {
    for status in [200, 401] {
        let host = with_shell(vec![
            identity_response(),
            worker(false),
            shell_ok(""),
            shell_ok(""),
        ]);
        let enrolled = if status == 200 {
            device()
        } else {
            http(status, json!({}))
        };
        *host.http_responses.lock().unwrap() =
            [probe(), enrolled, live(), changes(1, json!([]))].into();
        assert_eq!(
            dispatch(&host, "enroll_existing_account", json!({})).is_ok(),
            status == 200
        );
        let requests = host.shell_requests();
        let secret = body(&host, 1)["bootstrap_token"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(requests[2].stdin.as_ref().unwrap().contains(&secret));
        assert!(requests.iter().all(|req| !req.command.contains(&secret)));
        assert!(
            requests[3]
                .command
                .contains("secrets delete NACHO_BOOTSTRAP_TOKEN")
        );
    }
}

#[test]
fn worker_secrets_reject_reserved_names() {
    let host = with_config();
    let input = json!({"name":"NACHO_BOOTSTRAP_TOKEN","value":"deny"});
    assert!(dispatch(&host, "set_worker_secret", input).is_err());
    assert!(host.shell_requests().is_empty());
}

fn bundle() -> (Vec<Value>, Value) {
    let (archive, files) = tests_updates::busy::archive();
    let asset = "cf-build-output-isolate.tar.gz";
    let release = tests_updates::release(2);
    let api = release.worker_api;
    let index = json!({"worker_api":api,"release":release,"root":".cloudflare/output/v1",
        "tools":{"cf":"1.2.0"},"variants":{"isolate":{"asset":asset,"files":files}}});
    let sums = format!(
        "{}  cf-build-output.json\n{}  {asset}",
        hex_lower(Sha256::digest(index.to_string())),
        hex_lower(Sha256::digest(&archive))
    );
    let target = reply(
        json!({"ok":true,"release":release,"worker_api":api,"capabilities":["account_sync_v1"]}),
    );
    (
        vec![
            json!({"status":200,"body":sums}),
            reply(json!({})),
            reply(index),
            json!({"status":200,"body":STANDARD.encode(archive)}),
        ],
        target,
    )
}

#[test]
fn signed_deploy_requires_a_second_404_after_staging() {
    for absent in [true, false] {
        let host = with_shell(vec![
            identity_response(),
            shell_err("404 Not Found"),
            shell_ok(""),
            shell_err(""),
            if absent {
                shell_err("HTTP 404")
            } else {
                worker(true)
            },
            shell_ok(""),
            shell_ok(&worker_url()),
            shell_ok(""),
            shell_ok(""),
        ]);
        let (mut replies, target) = bundle();
        replies.extend([device(), target, changes(0, json!([]))]);
        *host.http_responses.lock().unwrap() = replies.into();
        let result = dispatch(&host, "deploy_new_account", json!({}));
        assert_eq!(result.is_ok(), absent, "{result:?}");
        let commands = host.shell_requests();
        assert!(
            commands
                .iter()
                .all(|r| !r.command.contains("--secrets-file"))
        );
        assert_eq!(
            commands
                .iter()
                .any(|r| r.command.contains("cf deploy --prebuilt")),
            absent
        );
        if absent {
            let requests = host.http_requests();
            assert!(
                requests[4]["url"]
                    .as_str()
                    .unwrap()
                    .ends_with("/sync/enroll")
            );
            assert!(requests[5]["url"].as_str().unwrap().ends_with("/health"));
            assert_eq!(
                requests[5]["headers"]["authorization"],
                "Bearer ndev_laptop"
            );
            assert_eq!(
                host.config().unwrap().api_token.as_deref(),
                Some("ndev_laptop")
            );
        }
    }
}

#[test]
fn portable_data_excludes_caches_navigation_and_machine_paths() {
    let host = with_config();
    put(
        &host,
        "providers",
        "acct:p",
        json!({"api_key":"key","fetched_models":["cache"],"fetched_labels":{"m":"label"}}),
    );
    put(
        &host,
        "ui_state",
        "studio",
        json!({"theme_mode":"light","drawer":"settings","active_view":"chat","selected_session_id":"s","status_banner":"ok","search_query":"q"}),
    );
    put(
        &host,
        "projects",
        "list",
        json!([{"name":"A","id":"a","root_path":"/desktop","worktrees":["wt"]}]),
    );
    put(&host, "project_session_roots", "s", json!("/local"));
    put(&host, "kernel_wasm", "p", json!("binary"));
    put(
        &host,
        "plugin_repos",
        "installed",
        json!({"p":{"version":"1","bytes":"binary"}}),
    );
    *host.http_responses.lock().unwrap() = [changes(0, json!([])), reply(json!({"rev":40}))].into();
    let result = dispatch(&host, "sync_now", Value::Null).unwrap();
    assert_eq!(result["last_pull_rev"], 0);
    let data = body(&host, 1).to_string();
    for key in ["api_key", "theme_mode", "version"] {
        assert!(data.contains(key))
    }
    for key in [
        "fetched",
        "drawer",
        "active_view",
        "selected_session_id",
        "status_banner",
        "search_query",
        "root_path",
        "worktrees",
        "binary",
    ] {
        assert!(!data.contains(key), "{key}: {data}");
    }
}

#[test]
fn hydration_recovery_preserves_local_roots_and_does_not_echo_tombstones() {
    let host = with_config();
    put(
        &host,
        "projects",
        "list",
        json!([{"id":"l","name":"A","root_path":"/local","remote_url":"git@host:org/repo.git"}]),
    );
    put(&host, "github", "config", json!({"token":"old"}));
    let items = json!([
        {"collection":"github","item_key":"config","value_json":null},
        {"collection":"projects","item_key":"project:r","value_json":json!({"id":"r","name":"Remote","remote_url":"https://host/org/repo"}).to_string()}
    ]);
    *host.http_responses.lock().unwrap() = [
        changes(7, json!([])),
        http(409, json!({"error":"hydrate_required"})),
        changes(8, items),
        changes(8, json!([])),
    ]
    .into();
    for _ in 0..2 {
        assert_eq!(
            dispatch(&host, "sync_now", Value::Null).unwrap()["pushed"],
            0
        );
    }
    let projects = host.stored("projects", "list").unwrap();
    assert_eq!(projects[0]["root_path"], "/local");
    assert_eq!(projects[0]["name"], "Remote");
    assert!(host.stored("github", "config").is_some());
    assert!(
        host.http_requests()[2]["url"]
            .as_str()
            .unwrap()
            .ends_with("after_rev=0")
    );
    assert!(
        host.http_requests()[3]["url"]
            .as_str()
            .unwrap()
            .ends_with("after_rev=8")
    );
}

#[test]
fn batches_and_local_deletions_use_wire_limits_and_null() {
    let host = with_config();
    for index in 0..257 {
        put(
            &host,
            "providers",
            &format!("cfg:{index}"),
            json!({"connected":true}),
        );
    }
    *host.http_responses.lock().unwrap() = [
        changes(0, json!([])),
        reply(json!({})),
        reply(json!({})),
        changes(257, json!([])),
        reply(json!({})),
    ]
    .into();
    dispatch(&host, "sync_now", Value::Null).unwrap();
    assert_eq!(
        body(&host, 1)["config_items"].as_array().unwrap().len(),
        256
    );
    assert_eq!(body(&host, 2)["config_items"].as_array().unwrap().len(), 1);
    block_on(crate::store::delete(&host, "providers", "cfg:0"));
    dispatch(&host, "sync_now", Value::Null).unwrap();
    assert_eq!(body(&host, 4)["config_items"][0]["value_json"], Value::Null);
}

#[test]
fn boat_secret_stays_on_stdin() {
    let host = with_config();
    *host.shell_responses.lock().unwrap() =
        [identity_response(), worker(false), shell_ok("")].into();
    host.http_responses.lock().unwrap().push_back(live());
    dispatch(
        &host,
        "set_worker_secret",
        json!({"name":"BOAT_API_KEY","value":"boat-private"}),
    )
    .unwrap();
    assert!(host.emitted().contains(&topics::UI_UPDATED.to_owned()));
    let shell = &host.shell_requests()[2];
    assert!(shell.command.contains("secrets update BOAT_API_KEY"));
    assert!(!shell.command.contains("boat-private"));
    assert!(shell.stdin.as_ref().unwrap().ends_with("boat-private"));
}

#[test]
fn saved_device_without_account_id_resolves_it_for_worker_secret() {
    let host = FakeHost::default();
    let saved = CloudflareConfig {
        account_id: None,
        deployment_id: Some("stable".into()),
        ..config()
    };
    put(&host, "runtime_cf", "config", json!(saved));
    *host.shell_responses.lock().unwrap() =
        [identity_response(), worker(false), shell_ok("")].into();
    host.http_responses.lock().unwrap().push_back(live());
    dispatch(
        &host,
        "set_worker_secret",
        json!({"name":"BOAT_API_KEY","value":"boat-private"}),
    )
    .unwrap();
    let shell = &host.shell_requests()[2];
    assert!(shell.command.contains("secrets update BOAT_API_KEY"));
    assert!(shell.stdin.as_ref().unwrap().starts_with(&"a".repeat(32)));
    assert!(shell.stdin.as_ref().unwrap().ends_with("boat-private"));
}

fn enrolled() -> FakeHost {
    let host = with_config();
    let cfg = CloudflareConfig {
        worker_api: 6,
        device_id: Some("dev_test".into()),
        deployment_id: Some("stable".into()),
        ..config()
    };
    put(&host, "runtime_cf", "config", json!(cfg));
    host
}

#[test]
fn timers_debounce_owned_events_and_cancel_on_sign_out() {
    let host = enrolled();
    block_on(api::mount(&host)).unwrap();
    for topic in [topics::UI_UPDATED, topics::GITHUB_UPDATED] {
        block_on(api::handle_event(&host, topic, Value::Null)).unwrap();
    }
    let timers = host.timers.lock().unwrap().clone();
    assert_eq!(timers[0]["delay_ms"], 30_000);
    assert_eq!(timers[0]["topic"], "runtime_cloudflare.profile_sync_pull");
    assert_eq!(timers[1]["delay_ms"], 2_000);
    assert_eq!(timers[1]["timer_id"], timers[2]["timer_id"]);
    assert_eq!(timers[1]["owner_plugin_id"], ID);
    dispatch(&host, "sign_out", Value::Null).unwrap();
    block_on(api::handle_event(&host, topics::UI_UPDATED, Value::Null)).unwrap();
    assert_eq!(host.timers.lock().unwrap().len(), 3);
    assert!(
        host.calls()
            .contains(&format!("{}.cancel_owner", services::TIMER))
    );
}

#[test]
fn replay_is_eager_for_five_then_lazy_and_keeps_cursors_on_domain_change() {
    let host = enrolled();
    let threads: Vec<_> = (1..=7)
        .map(|n| {
            json!({"session_id":format!("s{n}"),"title":"Seed","title_source":"seed",
        "kind":"thread","runtime_id":"cloudflare","created_at_ms":0,"updated_at_ms":n,
        "archived":false,"deleted":false,"last_seq":4,"model_json":null,"project_id":null,
        "parent_session_id":null,"forked_from_seq":null,"rev":n})
        })
        .collect();
    host.http_responses
        .lock()
        .unwrap()
        .push_back(reply(json!({"rev":7,"config_items":[],"threads":threads})));
    assert_eq!(
        dispatch(&host, "sync_now", Value::Null).unwrap()["pushed"],
        0
    );
    assert_eq!(
        *host.replayed.lock().unwrap(),
        ["s7", "s6", "s5", "s4", "s3"]
    );
    let key = |url: &str| json!([format!("{url}/sessions/s7/events"), "s7"]).to_string();
    put(&host, "remote_event_cursor", &key(&worker_url()), json!(4));
    let mut config = host.config().unwrap();
    config.worker_url = "https://custom.example".into();
    put(&host, "runtime_cf", "config", json!(config));
    put(
        &host,
        "ui_state",
        "studio",
        json!({"selected_session_id":"s1"}),
    );
    block_on(api::handle_event(
        &host,
        "runtime_cloudflare.profile_sync_push",
        Value::Null,
    ))
    .unwrap();
    assert_eq!(host.replayed.lock().unwrap().last().unwrap(), "s1");
    assert_eq!(
        host.stored("remote_event_cursor", &key(&config.worker_url)),
        Some(json!(4))
    );
    assert_eq!(host.http_requests().len(), 1);
    host.http_responses
        .lock()
        .unwrap()
        .push_back(changes(7, json!([])));
    block_on(api::handle_event(
        &host,
        "runtime_cloudflare.profile_sync_pull",
        Value::Null,
    ))
    .unwrap();
    assert!(
        host.http_requests()[1]["url"]
            .as_str()
            .unwrap()
            .ends_with("after_rev=7")
    );
}

#[test]
fn push_advances_last_pull_rev_only_when_contiguous_and_complete() {
    let host = enrolled();
    put(&host, "thread_titles", "settings", json!({"mode":"off"}));
    *host.http_responses.lock().unwrap() = [
        changes(10, json!([])),
        reply(json!({"rev":11,"applied_config":1,"applied_threads":0})),
        changes(11, json!([])),
    ]
    .into();
    let first = dispatch(&host, "sync_now", Value::Null).unwrap();
    assert_eq!(first["last_pull_rev"], 11);
    dispatch(&host, "sync_now", Value::Null).unwrap();
    assert!(
        host.http_requests()[2]["url"]
            .as_str()
            .unwrap()
            .ends_with("after_rev=11")
    );

    put(&host, "thread_titles", "settings", json!({"mode":"auto"}));
    *host.http_responses.lock().unwrap() = [
        changes(11, json!([])),
        reply(json!({"rev":15,"applied_config":1,"applied_threads":0})),
    ]
    .into();
    let gapped = dispatch(&host, "sync_now", Value::Null).unwrap();
    assert_eq!(gapped["last_pull_rev"], 11);
}

#[test]
fn replay_pending_uses_call_parallel_when_available() {
    let host = enrolled();
    *host.enable_parallel.lock().unwrap() = true;
    let threads: Vec<_> = (1..=3)
        .map(|n| {
            json!({"session_id":format!("p{n}"),"title":"Seed","title_source":"seed",
            "kind":"thread","runtime_id":"cloudflare","created_at_ms":0,"updated_at_ms":n,
            "archived":false,"deleted":false,"last_seq":2,"model_json":null,"project_id":null,
            "parent_session_id":null,"forked_from_seq":null,"rev":n})
        })
        .collect();
    host.http_responses
        .lock()
        .unwrap()
        .push_back(reply(json!({"rev":3,"config_items":[],"threads":threads})));
    dispatch(&host, "sync_now", Value::Null).unwrap();
    assert!(
        host.calls()
            .contains(&format!("{}.call_parallel", services::KERNEL_CONTROL))
    );
    assert_eq!(*host.replayed.lock().unwrap(), ["p3", "p2", "p1"]);
}

#[test]
fn switching_accounts_requests_interactive_login_before_discovery() {
    let host = with_shell(vec![shell_ok(""), identity_response(), shell_err("404 Not Found")]);
    let account = dispatch(&host, "discover_account", json!({"switch_account":true})).unwrap();
    assert_eq!(account["status"], "NewAccount");
    assert!(host.shell_requests()[0].command.contains("auth login"));
    assert!(host.config().is_none());
}

#[test]
fn sync_notifies_runtime_consumers_when_only_the_summary_changes() {
    let host = enrolled();
    for (ready, count) in [(true, 1), (true, 1), (false, 2)] {
        host.http_responses.lock().unwrap().push_back(reply(json!({
            "rev":1,"config_items":[],"threads":[],"summary":{"boat_ready":ready}
        })));
        dispatch(&host, "sync_now", Value::Null).unwrap();
        let trace = host.trace.lock().unwrap();
        let notifications = trace.iter().filter(|(topic, data)| {
            topic == topics::UI_UPDATED && data["pool_changed"] == true
        });
        assert_eq!(notifications.count(), count);
    }
}

#[test]
fn foreground_sync_defers_plugin_reconciliation_to_background_timer() {
    let host = enrolled();
    let installed = json!({
        "nacho.demo": {
            "plugin_id": "nacho.demo",
            "repo_id": "nacho-official",
            "version": "0.1.1",
            "repo_public_key": "pk",
            "sha256": "abc"
        }
    });
    let items = json!([{
        "collection": "plugins",
        "item_key": "plugin_repos.installed",
        "value_json": installed.to_string(),
        "updated_at_ms": 1,
        "rev": 1
    }]);
    host.http_responses
        .lock()
        .unwrap()
        .push_back(reply(json!({"rev":1,"config_items":items,"threads":[]})));
    let res = dispatch(&host, "sync_now", Value::Null).unwrap();
    assert_eq!(res["hydrated"], true);
    assert_eq!(res["pushed"], 0);
    assert!(
        !host
            .calls()
            .iter()
            .any(|call| call.starts_with(services::PLUGIN_REPOS))
    );
    assert!(
        host.calls()
            .contains(&format!("{}.schedule", services::TIMER))
    );
    let cfg = host.config().unwrap();
    let id = cfg.deployment_id.or(cfg.account_id).unwrap();
    let key = format!("sync_baseline:{id}");
    let saved = block_on(crate::store::get::<Value, _>(&host, "runtime_cf", &key))
        .unwrap()
        .unwrap();
    assert_eq!(saved["pending"]["nacho.demo"]["version"], "0.1.1");
    let timers = host.timers.lock().unwrap().clone();
    assert!(
        timers
            .iter()
            .any(|t| t["topic"] == "runtime_cloudflare.profile_sync_reconcile")
    );
}

#[path = "tests_watch.rs"]
mod watch;

fn hex_lower(bytes: impl AsRef<[u8]>) -> String {
    use std::fmt::Write as _;
    let bytes = bytes.as_ref();
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}
