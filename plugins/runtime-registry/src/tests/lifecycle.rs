use serde_json::json;

use nacho_contracts::runtime::RuntimeReadiness;

use super::{FakeHost, ok, register, target};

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
