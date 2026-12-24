use super::*;
use crate::{timer, tools};
use nacho_contracts::tools::InvokeToolRes;
use std::sync::atomic::Ordering;

fn invoke(
    host: &FakeHost,
    session: &str,
    name: &str,
    args: Value,
) -> Result<InvokeToolRes, HostError> {
    run(tools::invoke_tool(
        host,
        InvokeToolReq {
            session_id: session.into(),
            tool_name: name.into(),
            arguments: args,
            invocation: None,
        },
    ))
}

fn tool(host: &FakeHost, action: &str, args: Value) -> Value {
    let result = invoke(host, "news", &format!("timer_{action}"), args).unwrap();
    assert!(result.pending.is_none());
    serde_json::from_str(&result.output).unwrap()
}

fn create() -> Value {
    json!({"name":"Headlines","code":"console.log('no change'); return 'not a prompt';","every_ms":2000})
}

fn advance(host: &FakeHost, ms: u64) {
    host.time_offset.fetch_add(ms, Ordering::Relaxed);
    run(api::tick(host));
}

fn item(host: &FakeHost) -> Value {
    tool(host, "list", json!({}))["automations"][0].clone()
}

#[test]
fn once_after_two_hours_survives_remount_and_never_prompts() {
    let host = FakeHost {
        running: true,
        ..Default::default()
    };
    *host.code_output.lock().unwrap() = (0, "wake me".into(), String::new());
    let code = "await tools.send_to_thread({thread_id:event.payload.thread_id,message:'Dentist'})";
    let timer = tool(
        &host,
        "create",
        json!({"name":"Dentist","code":code,"delay_ms":7200000}),
    );
    assert_eq!(timer["next_run_at_ms"], NOW + 7200000);
    run(api::unmount(&host)).unwrap();
    run(api::mount(&host)).unwrap();
    assert_eq!(
        host.timers.lock().unwrap().last().unwrap()["delay_ms"],
        7200000
    );
    advance(&host, 7199999);
    assert!(host.code_requests.lock().unwrap().is_empty());
    advance(&host, 1);
    advance(&host, 1);
    check_event(&host, &timer, code);
    let saved = item(&host);
    assert_eq!(saved["status"], "done");
    assert_eq!(saved["last_status"], "completed");
    assert!(saved["last_output"].is_null());
    assert!(host.sent.lock().unwrap().is_empty());
    assert!(host.steer.lock().unwrap().is_empty());
    assert!(host.syncs.lock().unwrap().is_empty());
}

fn check_event(host: &FakeHost, timer: &Value, code: &str) {
    let requests = host.code_requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request["code"], code);
    assert_eq!(request["session_id"], "news");
    assert_eq!(request["invocation"]["external"], true);
    assert_eq!(request["bindings"]["guard"]["kind"], "timer");
    let event = &request["bindings"]["event"];
    assert_eq!(event["source"], "timer");
    assert_eq!(event["payload"]["thread_id"], "news");
    assert_eq!(event["payload"]["scheduled_at_ms"], NOW + 7200000);
    assert_eq!(event["payload"]["run_count"], 1);
    assert_eq!(event["payload"]["timer_id"], timer["id"]);
}

#[test]
fn pause_resume_manual_and_recurring_runs_share_limits() {
    let host = FakeHost::default();
    let id = tool(&host, "create", create())["id"].clone();
    let args = json!({"id":id});
    tool(&host, "pause", args.clone());
    advance(&host, 5000);
    assert!(invoke(&host, "news", "timer_run_now", args.clone()).is_err());
    assert!(host.code_requests.lock().unwrap().is_empty());
    tool(&host, "resume", args.clone());
    let updated = tool(
        &host,
        "update",
        json!({"id":id,"max_runs":2,"code":"return 42;"}),
    );
    assert_eq!(updated["action"]["revision"], 3);
    advance(&host, 0);
    assert_eq!(item(&host)["next_run_at_ms"], NOW + 6000);
    let final_run = tool(&host, "run_now", args.clone());
    assert_eq!(final_run["run_count"], 2);
    assert_eq!(final_run["status"], "done");
    assert!(invoke(&host, "news", "timer_run_now", args.clone()).is_err());
    advance(&host, 6000);
    let requests = host.code_requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["code"], "return 42;");
    assert_eq!(requests[1]["bindings"]["event"]["action"], "manual");
    assert!(requests[1]["bindings"]["event"]["payload"]["scheduled_at_ms"].is_null());
    tool(&host, "delete", args);
    assert!(item(&host).is_null());
}

#[test]
fn cron_expiry_and_errors_do_not_trigger_turns() {
    let host = FakeHost::default();
    let created = tool(
        &host,
        "create",
        json!({"name":"News","code":"return 3","trigger":{"cron":"* * * * *"}}),
    );
    let due = created["next_run_at_ms"].as_u64().unwrap();
    assert!(due > NOW && due <= NOW + 60000);
    *host.code_output.lock().unwrap() = (1, "wake".into(), "offline".into());
    advance(&host, due - NOW);
    assert_eq!(item(&host)["last_status"], "code_error");
    assert_eq!(item(&host)["last_output"], "offline");
    *host.pending.lock().unwrap() = Some(json!({"request_id":"decision","summary":"review"}));
    advance(&host, 60000);
    assert_eq!(item(&host)["last_status"], "approval_pending");
    tool(
        &host,
        "update",
        json!({"id":created["id"],"expires_at_ms":due+60001}),
    );
    advance(&host, 60000);
    assert_eq!(item(&host)["status"], "done");
    assert_eq!(host.code_requests.lock().unwrap().len(), 2);
    assert!(host.sent.lock().unwrap().is_empty());
}

#[test]
fn timers_reject_ambiguous_triggers_access_overrides_and_foreign_threads() {
    let host = FakeHost::default();
    for (key, val) in [
        ("code", json!(" ")),
        ("code", json!("x".repeat(32769))),
        ("prompt", json!("wake")),
        ("permission_mode", json!("full_access")),
        ("target_session_id", json!("other")),
        ("language", json!("sh")),
        ("delay_ms", json!(50)),
        ("trigger", json!({"every_ms":1000})),
        ("every_ms", json!(10)),
        ("max_runs", json!(0)),
    ] {
        let mut bad = create();
        bad[key] = val;
        assert!(invoke(&host, "news", "timer_create", bad).is_err(), "{key}");
    }
    assert!(invoke(&host, "child", "timer_create", create()).is_err());
    let created = tool(&host, "create", create());
    let args = json!({"id":created["id"]});
    let list = invoke(
        &host,
        "other",
        "timer_list",
        json!({"target_session_id":"news"}),
    )
    .unwrap();
    assert!(!list.output.contains("Headlines"));
    for action in ["update", "pause", "resume", "delete", "run_now"] {
        for family in ["schedule", "monitor", "timer"] {
            let name = format!("{family}_{action}");
            assert!(
                invoke(&host, "other", &name, args.clone()).is_err(),
                "{name}"
            );
        }
    }
    assert!(host.code_requests.lock().unwrap().is_empty());
    assert_eq!(item(&host)["status"], "active");
}

fn propose(host: &FakeHost) -> Value {
    let pending = invoke(host, "news", "timer_create", create())
        .unwrap()
        .pending
        .unwrap();
    assert!(pending.detail.contains("return 'not a prompt'"));
    json!({"request_id":pending.request_id,"action_id":"accept"})
}

#[test]
fn approvals_are_single_use_and_bound_to_mode_and_previous_state() {
    let host = FakeHost::default();
    *host.mode.lock().unwrap() = Some("supervised".into());
    let mut rejected = propose(&host);
    rejected["action_id"] = json!("reject");
    assert_eq!(
        run(timer::resolve(&host, rejected)).unwrap()["status"],
        "rejected"
    );
    let stale = propose(&host);
    *host.mode.lock().unwrap() = Some("auto".into());
    assert!(run(timer::resolve(&host, stale)).is_err());
    let accepted = propose(&host);
    assert!(item(&host).is_null());
    run(timer::resolve(&host, accepted.clone())).unwrap();
    assert!(run(timer::resolve(&host, accepted)).is_err());
    let id = item(&host)["id"].clone();
    let pending = invoke(
        &host,
        "news",
        "timer_update",
        json!({"id":id,"code":"return 'new'"}),
    )
    .unwrap()
    .pending
    .unwrap();
    tool(&host, "pause", json!({"id":id}));
    let approve = json!({"request_id":pending.request_id,"action_id":"accept"});
    assert!(run(timer::resolve(&host, approve)).is_err());
    assert_eq!(item(&host)["action"]["code"], create()["code"]);
    *host.mode.lock().unwrap() = Some("full_access".into());
    tool(&host, "resume", json!({"id":id}));
    advance(&host, 2000);
    assert_eq!(item(&host)["last_status"], "code_error");
    assert!(host.code_requests.lock().unwrap().is_empty());
}

#[test]
fn final_run_guard_requires_live_lease_owner_revision_and_run() {
    let host = FakeHost::default();
    let mut request = create();
    request["max_runs"] = json!(1);
    let id = tool(&host, "create", request)["id"].clone();
    advance(&host, 2000);
    let guard = host.code_requests.lock().unwrap()[0]["bindings"]["guard"].clone();
    let query = json!({"session":"news","guard":guard});
    let check = |query: Value| {
        run(api::dispatch(
            &host,
            services::AUTOMATIONS,
            "authorize_run",
            query,
        ))
        .unwrap()
    };
    assert!(check(query.clone()).is_null());
    let set_lease = || {
        let mut kv = host.kv.lock().unwrap();
        let saved = kv
            .get_mut(&("automations".into(), id.as_str().unwrap().into()))
            .unwrap();
        saved["action"]["lease_until_ms"] = json!(host.now_ms() + 500);
        saved["last_status"] = json!("running");
    };
    set_lease();
    *host.mode.lock().unwrap() = Some("supervised".into());
    assert_eq!(check(query.clone()), "supervised");
    for field in ["run", "revision"] {
        let mut stale = query.clone();
        stale["guard"][field] = json!(0);
        assert!(check(stale).is_null());
    }
    assert!(check(json!({"session":"other","guard":guard})).is_null());
    advance(&host, 501);
    assert_eq!(item(&host)["last_status"], "interrupted");
    assert!(check(query.clone()).is_null());
    assert_eq!(host.code_requests.lock().unwrap().len(), 1);
    set_lease();
    tool(&host, "pause", json!({"id":id}));
    assert!(check(query).is_null());
    assert_eq!(item(&host)["status"], "done");
}

#[test]
fn stale_due_snapshot_and_overlapping_runs_cannot_dispatch_twice() {
    let host = FakeHost::default();
    let id = tool(&host, "create", create())["id"].clone();
    let snapshot = run(api::list_all(&host)).unwrap().remove(0);
    advance(&host, 2000);
    assert!(run(timer::run(&host, snapshot, host.now_ms(), true)).is_err());
    {
        let mut kv = host.kv.lock().unwrap();
        let saved = kv
            .get_mut(&("automations".into(), id.as_str().unwrap().into()))
            .unwrap();
        saved["action"]["lease_until_ms"] = json!(host.now_ms() + 9000);
    }
    advance(&host, 2000);
    assert!(invoke(&host, "news", "timer_run_now", json!({"id":id})).is_err());
    assert_eq!(host.code_requests.lock().unwrap().len(), 1);
    assert_eq!(
        host.timers.lock().unwrap().last().unwrap()["delay_ms"],
        7000
    );
}

#[test]
fn legacy_stdout_monitor_still_delivers_a_prompt() {
    let host = FakeHost::default();
    *host.code_output.lock().unwrap() = (0, "breaking news".into(), String::new());
    invoke(
        &host,
        "news",
        "monitor_create",
        json!({"name":"News","delay_ms":1,
        "prompt":"Read {{output}}","code":"console.log('breaking news')"}),
    )
    .unwrap();
    advance(&host, 1);
    assert_eq!(
        host.sent.lock().unwrap()[0]["message"],
        "Read breaking news"
    );
}
