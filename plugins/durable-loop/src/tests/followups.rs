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

fn ids(response: &FollowUpApplyRes) -> Vec<&str> {
    response.items.iter().map(|item| item.id.as_str()).collect()
}

#[test]
fn followup_queue_reorders_changes_mode_and_removes() {
    let host = FakeHost::default();
    let a = apply(
        &host,
        json!({ "op": "add", "mode": "queue", "content": "first" }),
    );
    let a_id = a.item_id.clone().unwrap();
    let b = apply(
        &host,
        json!({ "op": "add", "mode": "queue", "content": "second" }),
    );
    let b_id = b.item_id.clone().unwrap();
    let c = apply(
        &host,
        json!({ "op": "add", "mode": "queue", "content": "third" }),
    );
    let c_id = c.item_id.clone().unwrap();
    assert_eq!(ids(&c), [a_id.as_str(), b_id.as_str(), c_id.as_str()]);
    let moved = apply(
        &host,
        json!({ "op": "move", "id": c_id, "before_id": a_id }),
    );
    assert_eq!(ids(&moved), [c_id.as_str(), a_id.as_str(), b_id.as_str()]);
    let held = apply(
        &host,
        json!({ "op": "set_mode", "id": b_id, "mode": "hold" }),
    );
    assert_eq!(held.items[2].mode, nacho_contracts::agent::FollowUpMode::Hold);
    let removed = apply(&host, json!({ "op": "remove", "id": a_id }));
    assert_eq!(ids(&removed), [c_id.as_str(), b_id.as_str()]);
    assert_eq!(list(&host).items.len(), 2);
    let cleared = apply(&host, json!({ "op": "clear" }));
    assert!(cleared.items.is_empty());
    assert!(list(&host).items.is_empty());
}

#[test]
fn steer_is_consumed_at_the_next_model_boundary_without_draining_tab() {
    let host = FakeHost::default();
    let mut cp = checkpoint(4);
    cp.phase = LoopPhase::PendingModel;
    block_on(store::save(&host, &cp)).unwrap();
    block_on(store::start_turn(&host, "session"));
    apply(
        &host,
        json!({"op":"add","mode":"queue","content":"afterwards"}),
    );
    apply(&host, json!({"op":"add","mode":"steer","content":"now"}));
    let take = || block_on(crate::followups::steering::take_local(&host, "session")).unwrap();
    assert_eq!(take()[0].content, "now");
    assert!(take().is_empty());
    assert_eq!(list(&host).items[0].content, "afterwards");
    assert!(!block_on(store::is_cancelled(&host, "session")));
}

#[test]
fn unsupported_steer_queues_in_place_and_never_cancels() {
    let host = FakeHost::default();
    let mut cp = checkpoint(4);
    cp.phase = LoopPhase::PendingExternal {
        service: "test.unsupported".to_owned(),
    };
    block_on(store::save(&host, &cp)).unwrap();
    block_on(store::start_turn(&host, "session"));
    apply(&host, json!({"op":"add","mode":"queue","content":"first"}));
    let result = apply(&host, json!({"op":"add","mode":"steer","content":"second"}));
    assert_eq!(result.items[0].content, "first");
    assert_eq!(
        result.items[1].mode,
        nacho_contracts::agent::FollowUpMode::Queue
    );
    assert!(!block_on(store::is_cancelled(&host, "session")));
}

#[test]
fn interrupt_promotes_item_to_front_and_unpauses_queue() {
    let host = FakeHost::default();
    let first = apply(
        &host,
        json!({ "op": "add", "mode": "queue", "content": "first" }),
    );
    let first_id = first.item_id.clone().unwrap();
    apply(&host, json!({ "op": "set_paused", "paused": true }));
    let second = apply(
        &host,
        json!({ "op": "add", "mode": "queue", "content": "second" }),
    );
    assert!(second.paused);
    let interrupt = apply(
        &host,
        json!({ "op": "add", "mode": "interrupt", "content": "now" }),
    );
    let interrupt_id = interrupt.item_id.clone().unwrap();
    assert!(!interrupt.paused);
    assert_eq!(
        ids(&interrupt),
        [interrupt_id.as_str(), first_id.as_str(), second.item_id.as_deref().unwrap()]
    );
    assert!(
        host.timers
            .lock()
            .unwrap()
            .iter()
            .any(|timer| timer.topic == api::FOLLOWUP_RESUME_TOPIC)
    );
}

#[test]
fn paused_queue_skips_held_items_and_resumes_in_order() {
    let host = FakeHost::default();
    block_on(store::save(&host, &checkpoint(4))).unwrap();
    let held = apply(
        &host,
        json!({ "op": "add", "mode": "hold", "content": "later" }),
    );
    let queued = apply(
        &host,
        json!({ "op": "add", "mode": "queue", "content": "next" }),
    );
    apply(&host, json!({ "op": "set_paused", "paused": true }));
    assert!(
        block_on(crate::followups::take_next(&host, "session"))
            .unwrap()
            .is_none()
    );
    apply(&host, json!({ "op": "set_paused", "paused": false }));
    let (next, _) = block_on(crate::followups::take_next(&host, "session"))
        .unwrap()
        .unwrap();
    assert_eq!(next.id, queued.item_id.unwrap());
    assert_eq!(list(&host).items.len(), 1);
    assert_eq!(list(&host).items[0].id, held.item_id.unwrap());
}

#[test]
fn scheduled_resume_runs_idle_followup_in_the_same_thread() {
    let host = FakeHost::default();
    block_on(store::save(&host, &checkpoint(4))).unwrap();
    host.completions
        .lock()
        .unwrap()
        .push_back(response("queued answer", Vec::new()));
    apply(
        &host,
        json!({ "op": "add", "mode": "queue", "content": "queued prompt" }),
    );
    assert!(
        host.timers
            .lock()
            .unwrap()
            .iter()
            .any(|timer| timer.topic == api::FOLLOWUP_RESUME_TOPIC)
    );
    block_on(api::handle_event(
        &host,
        api::FOLLOWUP_RESUME_TOPIC,
        json!({ "session_id": "session" }),
    ))
    .unwrap();
    let events = host.events.lock().unwrap().clone();
    assert!(
        events
            .iter()
            .any(|(kind, payload)| kind == "user_message" && payload["content"] == "queued prompt")
    );
    assert!(list(&host).items.is_empty());
    let requests = host.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].messages.iter().any(|message| message.content == "queued prompt"));
}

fn stop(host: &FakeHost) {
    block_on(api::dispatch(
        host,
        services::LOOP,
        "cancel_turn",
        json!({"session_id":"session"}),
    ))
    .unwrap();
}

#[test]
fn stop_pauses_only_existing_items_and_removing_the_last_one_resets_pause() {
    let host = FakeHost::default();
    let queue = || apply(&host, json!({"op":"add","mode":"queue","content":"next"}));
    stop(&host);
    assert!(!queue().paused);
    stop(&host);
    let list = list(&host);
    assert!(list.paused);
    assert_eq!(list.items.len(), 1);
    apply(&host, json!({"op":"remove","id":list.items[0].id}));
    assert!(!queue().paused);
}

#[test]
fn idle_wakeup_without_checkpoint_does_not_consume_a_message() {
    let host = FakeHost::default();
    apply(&host, json!({"op":"add","mode":"queue","content":"next"}));
    assert!(
        block_on(driver::run_followups(&host, "session"))
            .unwrap()
            .is_none()
    );
    assert_eq!(list(&host).items[0].content, "next");
}

#[test]
fn failed_admission_keeps_the_message_for_explicit_retry() {
    let host = FakeHost::default();
    block_on(store::save(&host, &checkpoint(4))).unwrap();
    let queued = apply(&host, json!({"op":"add","mode":"queue","content":"next"}));
    *host.checkpoint_save_fails.lock().unwrap() = true;
    let err = block_on(driver::run_followups(&host, "session")).unwrap_err();
    assert_eq!(err.code, "save_failed");
    let retained = list(&host);
    assert!(retained.paused);
    assert_eq!(retained.items, queued.items);
    assert!(!block_on(store::status(&host, "session")).unwrap().running);
    *host.checkpoint_save_fails.lock().unwrap() = false;
    host.completions
        .lock()
        .unwrap()
        .push_back(response("done", vec![]));
    apply(&host, json!({"op":"set_paused","paused":false}));
    block_on(driver::run_followups(&host, "session"))
        .unwrap()
        .unwrap();
    assert_eq!(requests(&host).len(), 1);
    assert!(list(&host).items.is_empty());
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

#[test]
fn queued_turn_does_not_replace_a_suspended_model_step() {
    let host = FakeHost::default();
    let mut suspended = checkpoint(4);
    suspended.phase = LoopPhase::PendingModel;
    block_on(store::save(&host, &suspended)).unwrap();
    let queued = apply(&host, json!({"op":"add","mode":"queue","content":"later"}));
    assert!(
        block_on(driver::run_followups(&host, "session"))
            .unwrap()
            .is_none()
    );
    assert_eq!(list(&host).items, queued.items);
    assert!(requests(&host).is_empty());
}
