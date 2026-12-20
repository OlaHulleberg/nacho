use nacho_contracts::agent::SteerRes;
use nacho_contracts::tools::TurnStatusRes;
use serde_json::json;

use nacho_contracts::runtime::RuntimeReadiness;

use super::{FakeHost, HostError, decode, ok, register, target};

fn register_pair(host: &FakeHost) {
    register(
        host,
        target(
            "local",
            "nacho.runtime.local",
            "service.runtime.local",
            50,
            RuntimeReadiness::Ready,
        ),
    );
    register(
        host,
        target(
            "remote",
            "nacho.runtime.remote",
            "service.runtime.remote",
            100,
            RuntimeReadiness::Ready,
        ),
    );
}

fn assign(host: &FakeHost, session_id: &str, runtime_id: &str) {
    ok(
        host,
        "set_thread_runtime",
        json!({ "session_id": session_id, "runtime_id": runtime_id }),
    );
}

fn status(host: &FakeHost, session_id: &str) -> TurnStatusRes {
    decode(ok(host, "turn_status", json!({ "session_id": session_id }))).expect("status")
}

#[test]
fn turn_status_reaches_the_remote_target_of_the_thread() {
    let host = FakeHost::default();
    register_pair(&host);
    assign(&host, "remote-1", "remote");
    assert!(status(&host, "remote-1").running);
    assert!(
        host.calls()
            .contains(&"service.runtime.remote.turn_status".to_owned())
    );
    assert!(
        !host
            .calls()
            .contains(&"service.runtime.local.turn_status".to_owned())
    );
}

#[test]
fn turn_status_reaches_the_local_target_of_the_thread() {
    let host = FakeHost::default();
    register_pair(&host);
    assign(&host, "local-1", "local");
    assert!(!status(&host, "local-1").running);
    assert!(
        host.calls()
            .contains(&"service.runtime.local.turn_status".to_owned())
    );
}

#[test]
fn cancel_turn_reaches_the_remote_target_of_the_thread() {
    let host = FakeHost::default();
    register_pair(&host);
    assign(&host, "remote-1", "remote");
    ok(&host, "cancel_turn", json!({ "session_id": "remote-1" }));
    assert!(
        host.calls()
            .contains(&"service.runtime.remote.cancel_turn".to_owned())
    );
    assert!(
        !host
            .calls()
            .contains(&"service.runtime.local.cancel_turn".to_owned())
    );
}

fn steer(host: &FakeHost, session_id: &str, content: &str) -> SteerRes {
    decode(ok(
        host,
        "steer",
        json!({ "session_id": session_id, "content": content }),
    ))
    .expect("steer")
}

#[test]
fn steer_reaches_the_remote_target_of_the_thread() {
    let host = FakeHost::default();
    register_pair(&host);
    assign(&host, "remote-1", "remote");
    assert_eq!(steer(&host, "remote-1", "focus").queued, 1);
    assert!(
        host.calls()
            .contains(&"service.runtime.remote.steer".to_owned())
    );
    assert!(
        !host
            .calls()
            .contains(&"service.runtime.local.steer".to_owned())
    );
}

#[test]
fn steer_reaches_the_local_target_of_the_thread() {
    let host = FakeHost::default();
    register_pair(&host);
    assign(&host, "local-1", "local");
    assert_eq!(steer(&host, "local-1", "focus").queued, 1);
    assert!(
        host.calls()
            .contains(&"service.runtime.local.steer".to_owned())
    );
}

#[test]
fn followups_reach_the_thread_runtime_and_fall_back_to_the_loop() {
    let host = FakeHost::default();
    register_pair(&host);
    assign(&host, "remote-1", "remote");
    let listed = ok(
        &host,
        "followups_read",
        json!({ "session_id": "remote-1" }),
    );
    assert_eq!(listed["session_id"], json!("remote-1"));
    ok(
        &host,
        "followups_apply",
        json!({
            "session_id": "remote-1",
            "op": { "op": "add", "mode": "queue", "content": "next" }
        }),
    );
    let calls = host.calls();
    assert!(calls.contains(&"service.runtime.remote.followups_read".to_owned()));
    assert!(calls.contains(&"service.runtime.remote.followups_apply".to_owned()));
    let fallback = FakeHost::default();
    register(
        &fallback,
        target(
            "local",
            "nacho.runtime.bare",
            "service.runtime.bare",
            100,
            RuntimeReadiness::Ready,
        ),
    );
    assign(&fallback, "bare-1", "local");
    ok(
        &fallback,
        "followups_read",
        json!({ "session_id": "bare-1" }),
    );
    let calls = fallback.calls();
    assert!(calls.contains(&"service.loop.followups_read".to_owned()));
}

#[test]
fn local_runtime_without_lifecycle_methods_falls_back_to_the_loop() {
    let host = FakeHost::default();
    register(
        &host,
        target(
            "local",
            "nacho.runtime.bare",
            "service.runtime.bare",
            100,
            RuntimeReadiness::Ready,
        ),
    );
    assign(&host, "bare-1", "local");
    assert!(status(&host, "bare-1").running);
    assert_eq!(steer(&host, "bare-1", "focus").queued, 2);
    ok(&host, "cancel_turn", json!({ "session_id": "bare-1" }));
    let calls = host.calls();
    assert!(calls.contains(&"service.runtime.bare.turn_status".to_owned()));
    assert!(calls.contains(&"service.runtime.bare.steer".to_owned()));
    assert!(calls.contains(&"service.loop.turn_status".to_owned()));
    assert!(calls.contains(&"service.loop.steer".to_owned()));
    assert!(calls.contains(&"service.loop.cancel_turn".to_owned()));
}

#[test]
fn lifecycle_calls_use_the_loop_before_any_runtime_registers() {
    let host = FakeHost::default();
    assert!(status(&host, "s1").running);
    assert_eq!(steer(&host, "s1", "focus").queued, 2);
    let calls = host.calls();
    assert!(calls.contains(&"service.loop.turn_status".to_owned()));
    assert!(calls.contains(&"service.loop.steer".to_owned()));
}

fn make_unavailable(host: &FakeHost, case: &str) {
    match case {
        "disabled" => {
            ok(
                host,
                "set_enabled",
                json!({"runtime_id":"remote","enabled":false}),
            );
        }
        "unregistered" => {
            ok(host, "unregister", json!({"id":"remote"}));
        }
        "inactive" => {
            *host.kernel.lock().unwrap() = Some(json!({"plugins":[
                {"id":"nacho.runtime.local","state":"Active"}
            ]}));
        }
        "offline" => register(
            host,
            target(
                "remote",
                "remote",
                "service.runtime.remote",
                100,
                RuntimeReadiness::Error,
            ),
        ),
        _ => register(
            host,
            target(
                "remote",
                "remote",
                "service.runtime.bare",
                100,
                RuntimeReadiness::Ready,
            ),
        ),
    }
}

#[test]
fn unavailable_remote_owners_never_route_turns_or_controls_locally() {
    for case in [
        "disabled",
        "unregistered",
        "inactive",
        "offline",
        "rejected",
    ] {
        let host = FakeHost::default();
        register_pair(&host);
        assign(&host, "s", "remote");
        make_unavailable(&host, case);
        let input = json!({
            "session_id":"s", "prompt":"hi", "content":"focus",
            "model_config":{"provider":"p","model":"m"}
        });
        for method in ["run_turn", "resume", "steer", "turn_status", "cancel_turn"] {
            let error = super::call(&host, method, input.clone()).unwrap_err();
            assert_eq!(error.code, "runtime_unavailable", "{case} {method}");
            assert!(error.message.contains("remote") && error.message.contains("retry"));
        }
        assert_eq!(
            ok(&host, "get_thread_runtime", input)["runtime_id"],
            "remote"
        );
        assert_eq!(host.stored("runtime_threads", "s"), Some(json!("remote")));
        assert!(
            host.calls().iter().all(
                |c| !c.starts_with("service.loop.") && !c.starts_with("service.runtime.local.")
            )
        );
    }
}

#[test]
fn remote_busy_turn_keeps_its_code_and_message() {
    let host = FakeHost::default();
    register_pair(&host);
    assign(&host, "s", "remote");
    let input = json!({
        "session_id":"s", "prompt":"hi", "model_config":{"provider":"p","model":"m"}
    });
    for method in ["run_turn", "resume"] {
        let error = super::call(&host, method, input.clone()).unwrap_err();
        assert_eq!(error.code, "turn_busy");
        assert_eq!(error.message, "Already running.");
    }
}

#[test]
fn remote_domain_errors_keep_their_code_and_message() {
    let host = FakeHost::default();
    register_pair(&host);
    assign(&host, "s", "remote");
    *host
        .remote_turn_error
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Some(HostError::new(
        "workspace_conflict",
        "Concurrent workspace edit: src/lib.rs",
    ));
    let input = json!({
        "session_id":"s", "prompt":"hi", "model_config":{"provider":"p","model":"m"}
    });
    for method in ["run_turn", "resume"] {
        let error = super::call(&host, method, input.clone()).unwrap_err();
        assert_eq!(error.code, "workspace_conflict");
        assert_eq!(error.message, "Concurrent workspace edit: src/lib.rs");
    }
}
