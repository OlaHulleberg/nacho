#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use nacho_contracts::agent::{
    FollowUpApplyRes, FollowUpDelivery, FollowUpListRes, FollowUpMode, InputDelivery, LoopCheckpoint,
    LoopPhase,
};

use super::*;
use crate::followups;
use crate::host::HostFuture;

struct SteerHost {
    fake: FakeHost,
    accept: AtomicBool,
    steer_calls: AtomicUsize,
    spawns: AtomicUsize,
    prompt: Mutex<Value>,
}

impl SteerHost {
    fn new(accept: bool) -> Self {
        Self {
            fake: FakeHost::default(),
            accept: AtomicBool::new(accept),
            steer_calls: AtomicUsize::new(0),
            spawns: AtomicUsize::new(0),
            prompt: Mutex::default(),
        }
    }
}

impl Host for SteerHost {
    fn spawn_followups(&self, _id: String) {
        self.spawns.fetch_add(1, Ordering::Relaxed);
    }
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        Box::pin(async move {
            if service == "test.ext" && method == "steer_external_turn" {
                self.steer_calls.fetch_add(1, Ordering::Relaxed);
                *self.prompt.lock().unwrap() = input["prompt"].clone();
                return Ok(json!({ "accepted": self.accept.load(Ordering::Relaxed) }));
            }
            self.fake.call(service, method, input).await
        })
    }

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<Value, HostError>> {
        self.fake.emit(topic, data)
    }
}

fn apply(host: &impl Host, op: Value) -> FollowUpApplyRes {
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

fn list(host: &impl Host) -> FollowUpListRes {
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

fn seed_external_turn(host: &SteerHost, turn_id: u64) {
    block_on(store::start_turn(host, "session"));
    let cp = LoopCheckpoint {
        stop: None,
        pre_model_step: None,
        session_id: "session".to_owned(),
        turn_id,
        step: 1,
        max_steps: 4,
        phase: LoopPhase::PendingExternal {
            service: "test.ext".to_owned(),
        },
        messages: Vec::new(),
        drop_on_compaction_indices: Vec::new(),
        model_config: model_config(),
        supports_vision: Some(true),
        supports_audio: None,
        context_window: None,
        prompt_usage: None,
    };
    block_on(store::save(host, &cp)).unwrap();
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
fn declined_external_steer_keeps_mode_and_blocks_same_turn_retry() {
    let host = SteerHost::new(false);
    seed_external_turn(&host, 3);
    let added = apply(
        &host,
        json!({"op":"add","mode":"steer","content":"use staging"}),
    );
    let id = added.item_id.unwrap();
    assert_eq!(added.items[0].mode, FollowUpMode::Steer);
    assert_eq!(added.items[0].delivery, FollowUpDelivery::Declined);
    assert_eq!(host.steer_calls.load(Ordering::Relaxed), 1);

    let queued = apply(&host, json!({"op":"set_mode","id":id,"mode":"queue"}));
    assert_eq!(queued.items[0].mode, FollowUpMode::Queue);
    assert_eq!(queued.items[0].delivery, FollowUpDelivery::Waiting);

    let retried = apply(&host, json!({"op":"set_mode","id":id,"mode":"steer"}));
    assert_eq!(retried.items[0].mode, FollowUpMode::Steer);
    assert_eq!(retried.items[0].delivery, FollowUpDelivery::Declined);
    assert_eq!(host.steer_calls.load(Ordering::Relaxed), 1);

    block_on(followups::steering::release(&host, "session", 3)).unwrap();
    let settled = list(&host);
    assert_eq!(settled.items[0].mode, FollowUpMode::Steer);
    assert_eq!(settled.items[0].delivery, FollowUpDelivery::Waiting);
}

#[test]
fn accepted_then_declined_receipt_keeps_steer_mode() {
    let mut host = SteerHost::new(true);
    host.fake.model_notices.push("Subagent completed".into());
    seed_external_turn(&host, 5);
    let added = apply(
        &host,
        json!({"op":"add","mode":"steer","content":"switch branch"}),
    );
    let id = added.item_id.unwrap();
    assert_eq!(
        *host.prompt.lock().unwrap(),
        "switch branch\n\nSubagent completed"
    );
    assert_eq!(added.items[0].content, "switch branch");
    assert_eq!(added.items[0].mode, FollowUpMode::Steer);
    assert_eq!(added.items[0].delivery, FollowUpDelivery::Sending);

    let receipt = InputDelivery {
        session_id: "session".to_owned(),
        turn_id: 5,
        id,
        delivered: false,
    };
    block_on(followups::steering::receive(&host, receipt)).unwrap();
    let after = list(&host);
    assert_eq!(after.items[0].mode, FollowUpMode::Steer);
    assert_eq!(after.items[0].delivery, FollowUpDelivery::Declined);
}

#[test]
fn steer_while_idle_starting_or_awaiting_approval_keeps_mode() {
    let idle = FakeHost::default();
    let res = apply(&idle, json!({"op":"add","mode":"steer","content":"idle"}));
    assert_eq!(res.items[0].mode, FollowUpMode::Steer);
    assert_eq!(res.items[0].delivery, FollowUpDelivery::Waiting);

    let starting = FakeHost::default();
    block_on(store::start_turn(&starting, "session"));
    let res = apply(
        &starting,
        json!({"op":"add","mode":"steer","content":"starting"}),
    );
    assert_eq!(res.items[0].mode, FollowUpMode::Steer);
    assert_eq!(res.items[0].delivery, FollowUpDelivery::Waiting);

    let approval = pending_approval_host();
    let turn = block_on(driver::run_turn(&approval, request(4, None))).unwrap();
    assert!(matches!(turn.phase, LoopPhase::PendingApproval { .. }));
    let res = apply(
        &approval,
        json!({"op":"add","mode":"steer","content":"approval"}),
    );
    assert_eq!(res.items[0].mode, FollowUpMode::Steer);
    assert_eq!(res.items[0].delivery, FollowUpDelivery::Waiting);
}

#[test]
fn external_audio_steer_keeps_mode_and_marks_declined() {
    let host = SteerHost::new(true);
    seed_external_turn(&host, 2);
    let res = apply(
        &host,
        json!({
            "op":"add",
            "mode":"steer",
            "content":"",
            "audio":[{"id":"a1","name":"clip.wav","mime_type":"audio/wav","size_bytes":3,"data_base64":"AAAA"}]
        }),
    );
    assert_eq!(res.items[0].mode, FollowUpMode::Steer);
    assert_eq!(res.items[0].delivery, FollowUpDelivery::Declined);
    assert_eq!(host.steer_calls.load(Ordering::Relaxed), 0);
}

#[test]
fn release_keeps_unsent_steer_and_requeues_unconfirmed_in_flight_steer() {
    let host = SteerHost::new(true);
    let unsent = apply(&host, json!({"op":"add","mode":"steer","content":"unsent"}));
    let unsent_id = unsent.item_id.unwrap();

    seed_external_turn(&host, 7);
    let inflight = apply(
        &host,
        json!({"op":"add","mode":"steer","content":"inflight"}),
    );
    let inflight_id = inflight.item_id.unwrap();
    apply(&host, json!({"op":"set_paused","paused":true}));

    block_on(followups::steering::release(&host, "session", 7)).unwrap();
    let after = list(&host);
    let unsent_item = after.items.iter().find(|it| it.id == unsent_id).unwrap();
    let inflight_item = after.items.iter().find(|it| it.id == inflight_id).unwrap();
    assert_eq!(unsent_item.mode, FollowUpMode::Steer);
    assert_eq!(unsent_item.delivery, FollowUpDelivery::Waiting);
    assert_eq!(inflight_item.mode, FollowUpMode::Steer);
    assert_eq!(inflight_item.delivery, FollowUpDelivery::Waiting);
}

#[test]
fn failed_attachment_resolution_declines_external_steer_without_leaving_it_in_flight() {
    let host = SteerHost::new(true);
    seed_external_turn(&host, 42);
    let op = json!({"op":"add","mode":"steer","content":"read","attachments":[{
        "id":"att_missing","name":"file.zip","size_bytes":3,"mime_type":"application/zip"
    }]});
    let result = block_on(api::dispatch(
        &host,
        services::LOOP,
        "followups_apply",
        json!({"session_id":"session","op":op}),
    ));
    assert_eq!(result.unwrap_err().code, "attachment_failed");
    assert_eq!(host.steer_calls.load(Ordering::Relaxed), 0);
    assert_eq!(list(&host).items[0].delivery, FollowUpDelivery::Declined);
}

#[test]
fn take_returns_only_the_removed_item_and_resets_pause() {
    let host = FakeHost::default();
    let add = || {
        apply(
            &host,
            json!({"op":"add","mode":"queue","content":"keep me"}),
        )
    };
    let id = add().item_id.unwrap();
    apply(&host, json!({"op":"set_paused","paused":true}));
    let result = apply(&host, json!({"op":"take","id":id}));
    let removed = result.removed.unwrap();
    assert_eq!(removed.id, id);
    assert_eq!(removed.content, "keep me");
    assert!(!result.paused);
    assert!(list(&host).items.is_empty());
    let next = add().item_id.unwrap();
    assert!(
        apply(&host, json!({"op":"remove","id":next}))
            .removed
            .is_none()
    );
}

#[test]
fn take_rejects_in_flight_messages() {
    let host = SteerHost::new(true);
    seed_external_turn(&host, 7);
    let queued = apply(
        &host,
        json!({"op":"add","mode":"steer","content":"sending"}),
    );
    let error = block_on(api::dispatch(
        &host,
        services::LOOP,
        "followups_apply",
        json!({"session_id":"session","op":{"op":"take","id":queued.item_id}}),
    ))
    .unwrap_err();
    assert_eq!(error.code, "already_sent");
    assert_eq!(list(&host).items.len(), 1);
}

#[test]
fn finished_unconfirmed_steer_drains_without_a_timer() {
    let host = SteerHost::new(true);
    seed_external_turn(&host, 7);
    apply(&host, json!({"op":"add","mode":"steer","content":"next"}));
    let mut cp = block_on(store::load(&host, "session")).unwrap().unwrap();
    cp.phase = LoopPhase::Completed {
        answer: "done".into(),
    };
    block_on(followups::steering::finish(&host, &mut cp)).unwrap();
    block_on(store::save(&host, &cp)).unwrap();
    block_on(store::finish_turn(&host, "session"));
    assert_eq!(list(&host).items[0].delivery, FollowUpDelivery::Waiting);
    host.fake
        .completions
        .lock()
        .unwrap()
        .push_back(response("answer", vec![]));
    let turn = block_on(driver::run_followups(&host, "session"))
        .unwrap()
        .unwrap();
    assert_eq!(turn.turn_id, 8);
    assert!(list(&host).items.is_empty());
    assert!(host.fake.timers.lock().unwrap().is_empty());
}

#[test]
fn interrupt_requests_cancel_without_pausing_and_idle_add_spawns() {
    let host = SteerHost::new(true);
    apply(&host, json!({"op":"add","mode":"queue","content":"later"}));
    assert_eq!(host.spawns.load(Ordering::Relaxed), 1);
    assert!(host.fake.timers.lock().unwrap().is_empty());
    seed_external_turn(&host, 7);
    let res = apply(
        &host,
        json!({"op":"add","mode":"interrupt","content":"now"}),
    );
    assert!(block_on(store::is_cancelled(&host, "session")));
    assert!(!res.paused);
    assert_eq!(
        block_on(followups::take_next(&host, "session"))
            .unwrap()
            .unwrap()
            .0
            .content,
        "now"
    );
}
