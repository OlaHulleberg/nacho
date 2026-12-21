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
    let next = block_on(crate::followups::take_next(&host, "session"))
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
