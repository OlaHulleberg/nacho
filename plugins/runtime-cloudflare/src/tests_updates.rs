use super::*;
use crate::manifest::{
    CLEAR_UPDATE_NOTICE_TOPIC, SIDEBAR_FOOTER_COMPACT_SLOT, SIDEBAR_FOOTER_SLOT,
    SIDEBAR_UPDATES_COMPACT_ID, SIDEBAR_UPDATES_ID,
};
use crate::sidebar_ui::{WorkerUpdatePhase, WorkerUpdateState};
use nacho_contracts::ui::UiSurface;

pub(super) fn release(sequence: u64) -> crate::release::Release {
    crate::release::Release {
        worker_api: 5,
        min_api: 5,
        max_api: 5,
        do_schema: 1,
        tag: crate::release::default_channel(),
        sequence,
        git_sha: format!("{sequence:040x}"),
        build_id: format!("build-{sequence}"),
    }
}

fn set_config(host: &FakeHost, cfg: CloudflareConfig) {
    host.store.lock().unwrap_or_else(|e| e.into_inner()).insert(
        ("runtime_cf".to_owned(), "config".to_owned()),
        serde_json::to_value(cfg).expect("config"),
    );
}

fn render_slot(host: &FakeHost, slot: &str) -> Value {
    dispatch(host, "render_ui", json!({ "slot": slot })).expect("render_ui")
}

#[test]
fn sidebar_strip_returns_null_when_disconnected_or_up_to_date() {
    let disconnected = FakeHost::default();
    assert!(render_slot(&disconnected, SIDEBAR_FOOTER_SLOT).is_null());
    assert!(render_slot(&disconnected, SIDEBAR_FOOTER_COMPACT_SLOT).is_null());

    let current = with_config();
    assert!(render_slot(&current, SIDEBAR_FOOTER_SLOT).is_null());
    assert!(render_slot(&current, SIDEBAR_FOOTER_COMPACT_SLOT).is_null());
}

#[test]
fn sidebar_strip_renders_outdated_and_updating_states() {
    let host = FakeHost::default();
    set_config(
        &host,
        CloudflareConfig {
            worker_api: 4,
            available: Some(release(2)),
            ..config()
        },
    );

    let outdated = render_slot(&host, SIDEBAR_FOOTER_SLOT);
    let surface: UiSurface = decode(outdated.clone()).expect("surface");
    assert_eq!(surface.id, SIDEBAR_UPDATES_ID);
    let text = outdated.to_string();
    assert!(text.contains("Cloud worker update"));
    assert!(text.contains("v4 → v5"));
    assert!(text.contains("update_worker"));
    assert!(text.contains("dismiss_worker_update"));

    let compact = render_slot(&host, SIDEBAR_FOOTER_COMPACT_SLOT);
    let compact_surface: UiSurface = decode(compact.clone()).expect("compact surface");
    assert_eq!(compact_surface.id, SIDEBAR_UPDATES_COMPACT_ID);
    assert!(compact.to_string().contains("upload"));

    block_on(crate::update::mark_updating(&host));
    let updating = render_slot(&host, SIDEBAR_FOOTER_SLOT).to_string();
    assert!(updating.contains("Updating worker…"));
    assert!(
        render_slot(&host, SIDEBAR_FOOTER_COMPACT_SLOT)
            .to_string()
            .contains("spinner")
    );
}

#[test]
fn sidebar_strip_renders_failed_and_succeeded_states_and_clears_notice() {
    let host = with_config();
    block_on(crate::update::mark_failed(
        &host,
        "Cloudflare API returned 503",
    ));
    let failed = render_slot(&host, SIDEBAR_FOOTER_SLOT).to_string();
    assert!(failed.contains("Cloud worker update failed"));
    assert!(failed.contains("Cloudflare API returned 503"));
    assert!(failed.contains("Retry"));
    assert!(
        render_slot(&host, SIDEBAR_FOOTER_COMPACT_SLOT)
            .to_string()
            .contains("alert-circle")
    );

    block_on(crate::update::mark_succeeded(&host));
    let ok = render_slot(&host, SIDEBAR_FOOTER_SLOT).to_string();
    assert!(ok.contains("Cloud worker updated"));
    assert!(host.calls().contains(&"service.timer.schedule".to_owned()));
    assert!(
        render_slot(&host, SIDEBAR_FOOTER_COMPACT_SLOT)
            .to_string()
            .contains("check-circle")
    );

    block_on(api::handle_event(&host, CLEAR_UPDATE_NOTICE_TOPIC, Value::Null)).expect("clear notice");
    assert!(render_slot(&host, SIDEBAR_FOOTER_SLOT).is_null());
}

#[test]
fn dismiss_hides_outdated_worker_strip_and_legacy_version_uses_friendly_subtitle() {
    let host = FakeHost::default();
    set_config(
        &host,
        CloudflareConfig {
            worker_api: 0,
            available: Some(release(2)),
            ..config()
        },
    );
    let outdated = render_slot(&host, SIDEBAR_FOOTER_SLOT).to_string();
    assert!(outdated.contains("Newer Nacho runtime available"));

    let dismiss = ui_action(&host, "dismiss_worker_update");
    assert!(dismiss.ok);
    assert!(render_slot(&host, SIDEBAR_FOOTER_SLOT).is_null());
    assert!(render_slot(&host, SIDEBAR_FOOTER_COMPACT_SLOT).is_null());
}

#[test]
fn mount_registers_sidebar_slots_and_resets_stale_updating_and_unmount_cleans_up() {
    let host = with_config();
    block_on(crate::update::save_update_state(
        &host,
        &WorkerUpdateState {
            phase: WorkerUpdatePhase::Updating,
            message: None,
            ..Default::default()
        },
    ))
    .expect("save state");
    block_on(api::mount(&host)).expect("mount");
    assert!(
        host.calls()
            .contains(&"service.ui.shell.register_slot_provider".to_owned())
    );
    let st = block_on(crate::update::load_update_state(&host));
    assert_eq!(st.phase, WorkerUpdatePhase::Idle);

    block_on(api::unmount(&host)).expect("unmount");
    assert!(
        host.calls()
            .contains(&"service.timer.cancel_owner".to_owned())
    );
    assert!(
        host.calls()
            .contains(&"service.ui.shell.unregister_plugin".to_owned())
    );
}

#[test]
fn observes_compatible_range_without_cli() {
    let mut live = release(40);
    live.worker_api = 6;
    live.max_api = 6;
    let host = with_http(json!({"ok":true, "worker_api":6, "release":live}));
    let mut current = config();
    block_on(crate::rollout::Record::observe(&host, &mut current)).unwrap();
    let observed = current.observed.as_ref().unwrap();
    assert!(observed.observed_at_ms > 0);
    assert_eq!(observed.release.as_ref(), Some(&live));
    assert!(!current.outdated());
    assert_eq!(host.http_requests().len(), 1);
    assert!(host.shell_requests().is_empty());
}

#[test]
fn invalid_health_cannot_authorize_replacement() {
    for (status, body) in [
        (404, json!({})),
        (401, json!({"ok":true, "worker_api":4})),
        (200, json!({"ok":false, "worker_api":4})),
        (
            200,
            json!({"ok":true, "worker_api":4, "release":release(1)}),
        ),
        (200, json!({"ok":true, "worker_api":4, "release":{}})),
    ] {
        let host = with_config();
        *host.http.lock().unwrap() = Some(json!({"status":status, "body":body.to_string()}));
        let before = CloudflareConfig {
            worker_api: 0,
            ..config()
        };
        let mut current = before;
        assert!(block_on(crate::rollout::Record::observe(&host, &mut current)).is_err());
        assert!(current.observed.is_none());
        assert!(host.shell_requests().is_empty());
    }
}

#[test]
fn signed_release_must_advance_identity_and_preserve_api_and_schema() {
    let channel = crate::release::default_channel();
    let old = release(7);
    let next = release(8);
    assert!(next.supported(&channel));
    assert!(next.newer_than(&old));
    assert!(!old.newer_than(&next));
    assert!(!next.newer_than(&next));
    let mut same = next.clone();
    same.build_id.clone_from(&old.build_id);
    assert!(!same.newer_than(&old));
    same = next.clone();
    same.git_sha.clone_from(&old.git_sha);
    assert!(!same.newer_than(&old));
    assert!(!next.supported("other-channel"));
    let mut future = next;
    future.worker_api = 6;
    future.max_api = 6;
    assert!(future.supported(&channel));
    future.min_api = 6;
    assert!(!future.supported(&channel));
    future.min_api = 5;
    future.do_schema = 2;
    assert!(!future.supported(&channel));
    assert!(!release(9).newer_than(&future));
}

#[test]
fn stale_health_cannot_reauthorize_a_previously_seen_build() {
    let host = with_http(json!({"ok":true, "worker_api":5, "release":release(8)}));
    let mut cfg = config();
    block_on(crate::rollout::Record::observe(&host, &mut cfg)).unwrap();
    let stale = with_http(json!({"ok":true, "worker_api":5, "release":release(5)}));
    block_on(crate::rollout::Record::observe(&stale, &mut cfg)).unwrap();
    for sequence in [6, 8] {
        let target = crate::release::Target {
            release: release(sequence),
            manifest_digest: "a".repeat(64),
        };
        assert!(
            block_on(crate::rollout::Record::negotiate(
                &host, &mut cfg, "account", target
            ))
            .is_err()
        );
    }
}

#[test]
fn mount_and_turn_do_not_deploy_releases() {
    let host = with_http(turn_body("active"));
    set_config(
        &host,
        CloudflareConfig {
            worker_api: 4,
            ..config()
        },
    );
    block_on(api::mount(&host)).unwrap();
    assert!(host.http_requests().is_empty());
    dispatch(&host, "run_turn", run_input("active")).unwrap();
    assert!(
        host.http_requests()
            .iter()
            .all(|r| !r["url"].as_str().unwrap().ends_with("/health"))
    );
    assert!(host.shell_requests().is_empty());
}

#[test]
fn legacy_observation_cannot_deploy_or_restore_a_disconnected_worker() {
    let host = with_http(json!({"ok":true,"worker_api":4}));
    block_on(crate::update::observe_legacy(&host, config()));
    assert_eq!(host.config().unwrap().worker_api, 4);
    assert!(ui_action(&host, "sign_out").ok);
    block_on(crate::update::observe_legacy(&host, config()));
    assert!(host.config().is_none());
    assert!(host.shell_requests().is_empty());
}

#[test]
fn pool_revisions_require_a_live_capability_on_this_deployment() {
    let host = with_config();
    let mut cfg = config();
    for advertised in [true, false] {
        let mut body = json!({"ok": true, "worker_api": 5, "release": release(1)});
        if advertised {
            body["capabilities"] = json!(["pool_revisions_v1"]);
        }
        *host.http.lock().unwrap() = Some(json!({"status":200, "body":body.to_string()}));
        cfg.observe(block_on(crate::release::probe(&host, &cfg)).unwrap());
        let current = cfg.observed.as_ref().unwrap();
        assert_eq!(current.capabilities.contains(&"pool_revisions_v1".to_owned()), advertised);
        assert!(current.compatible());
    }
}

#[test]
fn migrated_turn_never_exports_or_merges_session_configuration() {
    let mut body = turn_body("managed");
    body["step"] = json!(2);
    let host = with_http(body);
    let mut cfg = config();
    cfg.observe(crate::release::Observation {
        capabilities: vec!["pool_revisions_v1".into()],
        worker_api: 5,
        release: Some(release(1)),
        observed_at_ms: crate::release::now_ms(),
        highest_sequence: 1,
        manifest_digest: None,
    });
    set_config(&host, cfg);
    dispatch(&host, "run_turn", run_input("managed")).expect("turn");
    assert!(host.calls().iter().all(|call| !call.ends_with("_sync")));
    assert!(
        host.http_requests()
            .iter()
            .all(|req| !req["url"].as_str().unwrap().contains("_sync"))
    );
}

#[test]
fn configured_worker_opts_into_same_api_build_updates() {
    let host = FakeHost::default();
    let list = || block_on(crate::managed::dispatch(&host, "list", json!({}))).unwrap();
    assert_eq!(list(), json!([]));
    set_config(&host, config());
    assert_eq!(list()[0]["auto_update"], true);
    assert_eq!(list()[0]["can_apply"], false);
    set_config(
        &host,
        CloudflareConfig {
            available: Some(release(2)),
            ..config()
        },
    );
    let item = &list()[0];
    assert_eq!(item["auto_update"], true);
    assert_eq!(item["current_version"], item["latest_version"]);
    assert_eq!(item["status"], "available");
    assert_eq!(item["can_apply"], true);
}

const PROVIDER: &str = "service.update_provider.test";

fn managed_pool() -> (FakeHost, Value) {
    let item = json!({"id":"demo","label":"Demo","target":"remote","category":"Daemon","status":"current"});
    let host = with_http(json!([item]));
    let mut cfg = config();
    cfg.observe(crate::release::Observation {
        capabilities: vec!["pool_revisions_v1".into()],
        worker_api: 5,
        release: Some(release(1)),
        observed_at_ms: crate::release::now_ms(),
        highest_sequence: 1,
        manifest_digest: None,
    });
    let event = json!({"service":PROVIDER,"scope":[cfg.worker_url,cfg.account_id,cfg.channel]});
    set_config(&host, cfg);
    (host, event)
}

fn list_managed(host: &FakeHost, cached: bool) -> Value {
    dispatch(
        host,
        "pool_operation",
        json!({"service":PROVIDER,"method":"list","input":{"cached_only":cached}}),
    )
    .unwrap()
}

#[test]
fn managed_settings_read_cache_while_reconciliation_bypasses_it() {
    let (host, event) = managed_pool();
    assert_eq!(list_managed(&host, true), json!([]));
    assert!(host.http_requests().is_empty());
    assert!(host.calls().contains(&"service.timer.schedule".into()));
    block_on(crate::pool::updates::refresh(&host, event)).unwrap();
    assert_eq!(list_managed(&host, true)[0]["label"], "Demo");
    assert_eq!(host.http_requests().len(), 1);
    *host.http.lock().unwrap() = Some(json!({"status":200,"headers":{},"body":"[]"}));
    assert_eq!(list_managed(&host, false), json!([]));
    assert_eq!(host.http_requests().len(), 2);
}

#[test]
fn cached_inventory_survives_mutations_and_errors_until_a_successful_refresh() {
    let (host, event) = managed_pool();
    block_on(crate::pool::updates::refresh(&host, event.clone())).unwrap();
    *host.http.lock().unwrap() = Some(json!({"status":200,"body":"{}"}));
    dispatch(
        &host,
        "pool_operation",
        json!({"service":PROVIDER,"method":"apply","input":{"id":"demo"}}),
    )
    .unwrap();
    assert_eq!(list_managed(&host, true)[0]["label"], "Demo");
    assert_eq!(
        host.calls()
            .iter()
            .filter(|c| *c == "service.timer.schedule")
            .count(),
        1
    );
    let emitted = host.emitted();
    for (status, body) in [(503, "[]"), (200, "invalid")] {
        *host.http.lock().unwrap() = Some(json!({"status":status,"body":body}));
        block_on(crate::pool::updates::refresh(&host, event.clone())).unwrap();
        assert_eq!(list_managed(&host, true)[0]["label"], "Demo");
        assert_eq!(host.emitted(), emitted);
    }
    *host.http.lock().unwrap() = Some(json!({"status":200,"body":"[]"}));
    block_on(crate::pool::updates::refresh(&host, event)).unwrap();
    assert_eq!(list_managed(&host, true), json!([]));
}

fn assert_stayed_ready(host: &FakeHost) {
    let registrations = host.registered();
    assert!(registrations.len() >= 2);
    for input in registrations {
        let registration: RegisterRuntimeReq = decode(input).unwrap();
        assert_eq!(registration.target.readiness, RuntimeReadiness::Ready);
    }
}

#[test]
fn managed_apply_revalidates_current_worker_without_leaving_ready() {
    use sha2::{Digest, Sha256};

    let host = with_shell(vec![identity_response(), shell_ok("")]);
    set_config(&host, config());
    block_on(api::mount(&host)).unwrap();
    let index = json!({
        "worker_api":5, "release":release(2), "root":".cloudflare/output/v1",
        "tools":{"cf":"1.1.0"}, "variants":{}
    })
    .to_string();
    let sums = format!("{:x}  cf-build-output.json", Sha256::digest(&index));
    let health = json!({"ok":true, "worker_api":5, "release":release(2)});
    *host.http_responses.lock().unwrap() = [sums, "{}".into(), index, health.to_string()]
        .map(|body| json!({"status":200,"body":body,"headers":{}}))
        .into();
    let req = json!({"id":"worker","background":true});
    let result = block_on(crate::managed::dispatch(&host, "apply", req)).unwrap();
    assert_eq!(result["outcome"], "up_to_date", "{result}");
    assert_eq!(result["data"]["changed"], false);
    assert_stayed_ready(&host);
}

#[test]
fn automatic_update_failure_keeps_worker_ready_but_initial_setup_reports_progress() {
    let host = with_shell(vec![identity_response()]);
    set_config(&host, config());
    block_on(api::mount(&host)).unwrap();
    *host.http.lock().unwrap() = Some(json!({"status":200,"body":r#"{"ok":true,"worker_api":4}"#}));
    assert!(
        !block_on(crate::update::run_update_worker(&host, false))
            .unwrap()
            .ok
    );
    let state = block_on(crate::update::load_update_state(&host));
    assert_eq!(state.phase, WorkerUpdatePhase::Failed);
    assert_stayed_ready(&host);

    let initial = with_shell(vec![identity_response()]);
    assert!(block_on(provision::deploy_worker(&initial, None, true)).is_err());
    assert_eq!(
        initial.last_registered().target.readiness,
        RuntimeReadiness::SettingUp
    );
}

#[test]
fn background_request_defers_an_active_update_without_changing_state() {
    let host = with_config();
    block_on(crate::update::mark_updating(&host));
    for method in ["check", "apply"] {
        let req = json!({"id":"worker","background":true});
        let result = block_on(crate::managed::dispatch(&host, method, req)).unwrap();
        assert_eq!(result["outcome"], "deferred_busy");
    }
    assert!(host.shell_requests().is_empty());
    assert!(host.http_requests().is_empty());
    assert_eq!(
        block_on(crate::update::load_update_state(&host)).phase,
        WorkerUpdatePhase::Updating
    );
}

#[path = "tests_busy.rs"]
pub(super) mod busy;

#[test]
fn fast_commands_and_version_probe_have_separate_short_deadlines() {
    use crate::cli::{Command, run};
    let host = with_shell(vec![shell_ok(""); 8]);
    for command in [
        Command::Whoami,
        Command::Verify(b"", b""),
        Command::Workers,
        Command::Containers,
        Command::Instances("item"),
        Command::Buckets,
        Command::Deploy("", None),
    ] {
        block_on(run(&host, "", command)).unwrap();
    }
    let requests = host.shell_requests();
    assert_eq!(requests.len(), 8);
    for request in &requests[..7] {
        assert!(matches!(request.timeout_ms, Some(1..=15_000)));
    }
    assert!(requests[6].command.contains("cf --version"));
    assert!(requests[7].command.contains("cf deploy"));
    assert_eq!(requests[7].timeout_ms, Some(300_000));
}

#[test]
fn interrupted_update_expires_without_remounting() {
    let host = with_config();
    block_on(crate::update::mark_updating(&host));
    let mut state = block_on(crate::update::load_update_state(&host));
    assert!(state.expires_at_ms.unwrap() > crate::release::now_ms());
    state.expires_at_ms = Some(1);
    block_on(crate::update::save_update_state(&host, &state)).unwrap();
    block_on(api::handle_event(&host, CLEAR_UPDATE_NOTICE_TOPIC, Value::Null)).unwrap();
    let strip = render_slot(&host, SIDEBAR_FOOTER_SLOT).to_string();
    assert!(strip.contains("Retry") && strip.contains("timed out"));
    let list = block_on(crate::managed::dispatch(&host, "list", json!({}))).unwrap();
    assert_eq!(list[0]["status"], "failed");
    assert_eq!(list[0]["can_apply"], true);
}

fn signed_bundle(seq: u64) -> (String, String) {
    use sha2::{Digest, Sha256};

    let index = json!({
        "worker_api": 5, "release": release(seq), "root": ".cloudflare/output/v1",
        "tools": {"cf": "1.1.0"}, "variants": {}
    })
    .to_string();
    let sums = format!("{:x}  cf-build-output.json", Sha256::digest(&index));
    (sums, index)
}

#[test]
fn check_worker_skips_whoami_and_reuses_verified_release_on_304_and_same_digest() {
    let host = with_shell(vec![shell_ok("")]);
    set_config(&host, config());
    let (sums, index) = signed_bundle(2);
    let health = json!({"ok": true, "worker_api": 5, "release": release(1)}).to_string();
    *host.http_responses.lock().unwrap() = [
        json!({"status": 200, "body": health, "headers": {}}),
        json!({"status": 200, "body": sums, "headers": {"etag": "\"v2\""}}),
        json!({"status": 200, "body": "{}", "headers": {}}),
        json!({"status": 200, "body": index, "headers": {}}),
        json!({"status": 200, "body": health, "headers": {}}),
        json!({"status": 304, "body": "", "headers": {"etag": "\"v2\""}}),
        json!({"status": 200, "body": health, "headers": {}}),
        json!({"status": 200, "body": sums, "headers": {"etag": "\"v2-b\""}}),
    ]
    .into();
    let req = json!({"id": "*", "ids": ["worker"]});
    for _ in 0..3 {
        let res = block_on(crate::managed::dispatch(&host, "check", req.clone())).unwrap();
        assert_eq!(res["ok"], true, "{res}");
        assert_eq!(res["data"]["available"]["sequence"], 2);
    }
    let shells = host.shell_requests();
    assert_eq!(shells.len(), 1);
    assert!(shells[0].command.contains("gh attestation verify"));
    assert!(!shells[0].command.contains("cf auth whoami"));
    let reqs = host.http_requests();
    assert_eq!(reqs[0]["timeout_ms"], 5_000);
    assert_eq!(reqs[5]["headers"]["if-none-match"], "\"v2\"");
    assert_eq!(reqs[7]["headers"]["if-none-match"], "\"v2\"");
}

#[test]
fn verified_release_cache_re_verifies_on_digest_url_or_policy_change_and_rejects_env_mismatch() {
    let host = with_shell(vec![shell_ok(""), shell_ok(""), shell_ok("")]);
    set_config(&host, config());
    let (sums2, idx2) = signed_bundle(2);
    let (sums3, idx3) = signed_bundle(3);
    let health = json!({"ok": true, "worker_api": 5, "release": release(1)}).to_string();
    *host.http_responses.lock().unwrap() = [
        json!({"status": 200, "body": health, "headers": {}}),
        json!({"status": 200, "body": sums2, "headers": {"etag": "\"v2\""}}),
        json!({"status": 200, "body": "{}", "headers": {}}),
        json!({"status": 200, "body": idx2, "headers": {}}),
        json!({"status": 200, "body": health, "headers": {}}),
        json!({"status": 200, "body": sums3, "headers": {"etag": "\"v3\""}}),
        json!({"status": 200, "body": "{}", "headers": {}}),
        json!({"status": 200, "body": idx3, "headers": {}}),
    ]
    .into();
    let res2 = block_on(crate::update::check_worker(&host)).unwrap();
    assert_eq!(res2.data["available"]["sequence"], 2);
    let res3 = block_on(crate::update::check_worker(&host)).unwrap();
    assert_eq!(res3.data["available"]["sequence"], 3);
    assert_eq!(host.shell_requests().len(), 2);

    host.set_env("NACHO_CF_WORKER_BUNDLE_URL", "https://mirror.example/rel");
    *host.http_responses.lock().unwrap() = [
        json!({"status": 200, "body": health, "headers": {}}),
        json!({"status": 200, "body": sums3, "headers": {}}),
        json!({"status": 200, "body": "{}", "headers": {}}),
        json!({"status": 200, "body": idx3, "headers": {}}),
    ]
    .into();
    assert!(block_on(crate::update::check_worker(&host)).unwrap().ok);
    assert_eq!(host.shell_requests().len(), 3);
    assert!(host.http_requests()[9]["headers"].get("if-none-match").is_none());

    host.set_env("CLOUDFLARE_ACCOUNT_ID", &"c".repeat(32));
    let mismatch = block_on(crate::update::check_worker(&host)).unwrap();
    assert!(!mismatch.ok);
    assert!(mismatch.message.unwrap().contains("mismatch"));
}

#[test]
fn verified_release_cache_rejects_stale_policy_version_and_unsolicited_304() {
    let host = with_shell(vec![shell_ok(""), shell_ok("")]);
    set_config(&host, config());
    let (sums, idx) = signed_bundle(2);
    let health = json!({"ok": true, "worker_api": 5, "release": release(1)}).to_string();
    *host.http_responses.lock().unwrap() = [
        json!({"status": 200, "body": health, "headers": {}}),
        json!({"status": 200, "body": sums, "headers": {"etag": "\"v2\""}}),
        json!({"status": 200, "body": "{}", "headers": {}}),
        json!({"status": 200, "body": idx, "headers": {}}),
    ]
    .into();
    assert!(block_on(crate::update::check_worker(&host)).unwrap().ok);
    {
        let mut store = host.store.lock().unwrap();
        let entry = store
            .get_mut(&("runtime_cf".to_owned(), "verified_release_v1".to_owned()))
            .unwrap();
        entry["policy_version"] = json!(0);
    }
    *host.http_responses.lock().unwrap() = [
        json!({"status": 200, "body": health, "headers": {}}),
        json!({"status": 304, "body": "", "headers": {}}),
    ]
    .into();
    let rejected = block_on(crate::update::check_worker(&host)).unwrap();
    assert!(!rejected.ok);
    assert!(host.http_requests()[5]["headers"].get("if-none-match").is_none());

    *host.http_responses.lock().unwrap() = [
        json!({"status": 200, "body": health, "headers": {}}),
        json!({"status": 200, "body": sums, "headers": {"etag": "\"v2\""}}),
        json!({"status": 200, "body": "{}", "headers": {}}),
        json!({"status": 200, "body": idx, "headers": {}}),
    ]
    .into();
    assert!(block_on(crate::update::check_worker(&host)).unwrap().ok);
    assert_eq!(host.shell_requests().len(), 2);
}
