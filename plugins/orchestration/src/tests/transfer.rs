use super::*;
use crate::transfer::{FileTransfer, run as transfer};

fn push() -> Value {
    json!({"thread_id":"worker", "direction":"push","source":"container","source_path":"a","destination":"b"})
}

#[test]
fn rejects_ambiguous_paths_and_untrusted_authority_fields() {
    for key in ["source_path", "destination"] {
        for bad in [
            "", "a/..", "/tmp/x", "a/../b", "a//b", ".env", "a/.git/x", "a\\b", "a:b", "a\0b", " x",
        ] {
            let mut req = push();
            req[key] = json!(bad);
            assert!(!serde_json::from_value::<FileTransfer>(req).unwrap().valid());
        }
    }
    for key in [
        "caller",
        "caller_session_id",
        "root",
        "object",
        "url",
        "overwrite",
    ] {
        let mut req = push();
        req[key] = json!("injected");
        assert!(serde_json::from_value::<FileTransfer>(req).is_err());
    }
}

#[test]
fn scoped_ids_cannot_be_paths_or_pulled_user_inputs() {
    let mut req: FileTransfer = serde_json::from_value(push()).unwrap();
    req.source = crate::TransferSource::Output;
    req.source_path = "../".repeat(22);
    assert!(!req.valid());
    req.source_path = "a".repeat(64);
    assert!(req.valid());
    req.source = crate::TransferSource::Attachment;
    req.source_path = "att_123".into();
    assert!(req.valid());
    req.direction = crate::Direction::Pull;
    assert!(!req.valid());
}

#[test]
fn only_direct_launcher_can_transfer_and_grants_do_not_survive_target_recreation() {
    let host = FakeHost::default();
    *host.runtimes.lock().unwrap() = Some(ListRuntimesRes {
        runtimes: vec![runtime_target("local")],
        default_runtime_id: "local".into(),
    });
    for id in ["a", "other"] {
        host.handle_session("create_session", json!({"id":id}))
            .unwrap();
    }
    let launched = invoke(&host, "a", "launch_thread", json!({"title":"worker"}));
    let id = launched["session"]["id"].as_str().unwrap();
    let mut req = push();
    req["thread_id"] = json!(id);
    let error = |caller| run(transfer(&host, caller, req.clone())).unwrap_err().code;
    assert_eq!(error("other"), "transfer_denied");
    assert_eq!(error(id), "transfer_denied");
    assert_eq!(error("missing"), "transfer_denied");
    assert_eq!(error("a"), "service_not_found");
    host.sessions.lock().unwrap().get_mut("a").unwrap().created_at_ms = 12;
    assert_eq!(error("a"), "transfer_denied");
    host.sessions.lock().unwrap().get_mut("a").unwrap().created_at_ms = 0;
    host.sessions.lock().unwrap().get_mut(id).unwrap().archived = true;
    assert_eq!(error("a"), "transfer_denied");
    host.sessions.lock().unwrap().get_mut(id).unwrap().archived = false;
    host.thread_runtimes
        .lock()
        .unwrap()
        .insert(id.into(), "remote".into());
    assert_eq!(error("a"), "transfer_denied");
    host.thread_runtimes.lock().unwrap().remove(id);
    host.sessions
        .lock()
        .unwrap()
        .get_mut(id)
        .unwrap()
        .created_at_ms += 1;
    assert_eq!(error("a"), "transfer_denied");
}

#[test]
fn cloud_parent_can_push_and_pull_direct_child_without_launcher() {
    let host = FakeHost {
        cloud: true,
        ..FakeHost::default()
    };
    for id in ["parent", "other"] {
        host.handle_session("create_session", json!({"id":id}))
            .unwrap();
    }
    host.handle_session(
        "create_child_session",
        json!({
            "id":"worker", "parent_session_id":"parent", "title":"Worker"
        }),
    )
    .unwrap();
    for direction in ["push", "pull"] {
        let mut req = push();
        req["direction"] = json!(direction);
        assert_eq!(
            run(transfer(&host, "parent", req.clone())).unwrap()["size_bytes"],
            42
        );
        for caller in ["other", "worker"] {
            assert_eq!(
                run(transfer(&host, caller, req.clone())).unwrap_err().code,
                "transfer_denied"
            );
        }
    }
}
