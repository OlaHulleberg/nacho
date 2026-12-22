#![allow(clippy::unwrap_used)]

use nacho_contracts::agent::{FollowUpApplyRes, FollowUpListRes};

use super::*;

fn apply(host: &FakeHost, op: Value) -> FollowUpApplyRes {
    decode(
        block_on(api::dispatch(
            host,
            services::LOOP,
            "followups_apply",
            json!({ "session_id": "session", "op": op }),
        ))
        .unwrap(),
    )
    .unwrap()
}

fn list(host: &FakeHost) -> FollowUpListRes {
    decode(
        block_on(api::dispatch(
            host,
            services::LOOP,
            "followups_read",
            json!({ "session_id": "session" }),
        ))
        .unwrap(),
    )
    .unwrap()
}

#[test]
fn queue_waits_for_tool_approval_but_interrupt_supersedes_it() {
    let host = pending_approval_host();
    let turn = block_on(driver::run_turn(&host, request(4, None))).unwrap();
    assert!(matches!(turn.phase, LoopPhase::PendingApproval { .. }));
    apply(&host, json!({"op":"add","mode":"queue","content":"later"}));
    assert!(
        block_on(driver::run_followups(&host, "session"))
            .unwrap()
            .is_none()
    );
    assert_eq!(requests(&host).len(), 1);
    apply(
        &host,
        json!({"op":"add","mode":"interrupt","content":"now"}),
    );
    host.completions
        .lock()
        .unwrap()
        .push_back(response("done", vec![]));
    let end = block_on(driver::run_followups(&host, "session"))
        .unwrap()
        .unwrap();
    assert_eq!(end.turn_id, 3);
    assert!(list(&host).items.is_empty());
    let messages = requests(&host);
    assert_eq!(messages[1].messages.last().unwrap().content, "now");
    assert_eq!(messages[2].messages.last().unwrap().content, "later");
}
