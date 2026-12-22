#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::future::Future;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::task::{Context, Poll, Waker};

use nacho_contracts::agent::{
    ClearRes, CompactRes, ExternalTurnReq, ExternalTurnRes, LoopPhase, PreTurnPayload, ResumeReq,
};
use nacho_contracts::{services, topics};
use serde_json::{Value, json};
use tokio::sync::Notify;

use super::compact_tests::stored_checkpoint;
use super::{FakeHost, block_on, event_kinds, model_config, request, requests, response};
use crate::host::{Host, HostError, HostFuture, decode, encode};
use crate::{api, driver, store};

const EXT_SERVICE: &str = "service.external_loop";
const EXT_SERVICE_B: &str = "service.external_loop_b";

struct ExternalHost {
    fake: FakeHost,
    route_external: AtomicBool,
    ext_service: Mutex<&'static str>,
    ext_requests: Mutex<Vec<ExternalTurnReq>>,
    ext_reply: Mutex<Option<Result<ExternalTurnRes, HostError>>>,
    cancel_events: Mutex<Vec<Value>>,
    hold_external: AtomicBool,
    hold_call: Mutex<Option<(&'static str, &'static str)>>,
    hold_topic: Mutex<Option<&'static str>>,
    paused: AtomicUsize,
    release: Notify,
}

impl Default for ExternalHost {
    fn default() -> Self {
        Self {
            fake: FakeHost::default(),
            route_external: AtomicBool::new(true),
            ext_service: Mutex::new(EXT_SERVICE),
            ext_requests: Mutex::default(),
            ext_reply: Mutex::default(),
            cancel_events: Mutex::default(),
            hold_external: AtomicBool::new(false),
            hold_call: Mutex::default(),
            hold_topic: Mutex::default(),
            paused: AtomicUsize::new(0),
            release: Notify::new(),
        }
    }
}

impl ExternalHost {
    fn set_answer(&self, answer: &str) {
        *self.ext_reply.lock().unwrap() = Some(Ok(ExternalTurnRes {
            answer: answer.to_owned(),
            prompt_tokens: None,
            context_window: None,
        }));
    }

    fn set_error(&self, code: &str, message: &str) {
        *self.ext_reply.lock().unwrap() = Some(Err(HostError::new(code, message)));
    }
}

impl Host for ExternalHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        Box::pin(async move {
            let target = *self
                .ext_service
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if (service, method) == (target, "run_external_turn") {
                self.ext_requests
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .push(decode(input)?);
                if self.hold_external.load(Ordering::Relaxed) {
                    self.paused.fetch_add(1, Ordering::Relaxed);
                    self.release.notified().await;
                }
                let reply = self
                    .ext_reply
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .clone()
                    .unwrap_or_else(|| Ok(ExternalTurnRes::default()))?;
                return encode(&reply);
            }
            let held = *self
                .hold_call
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if held == Some((service, method)) && self.paused.fetch_add(1, Ordering::Relaxed) == 0 {
                self.release.notified().await;
            }
            self.fake.call(service, method, input).await
        })
    }

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<Value, HostError>> {
        Box::pin(async move {
            if topic == topics::AGENT_CANCEL_REQUESTED {
                self.cancel_events
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .push(data.clone());
            }
            let value = self.fake.emit(topic, data).await?;
            let held = *self
                .hold_topic
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if held == Some(topic) && self.paused.fetch_add(1, Ordering::Relaxed) == 0 {
                self.release.notified().await;
            }
            if topic != topics::AGENT_PRE_TURN || !self.route_external.load(Ordering::Relaxed) {
                return Ok(value);
            }
            let mut payload: PreTurnPayload = decode(value)?;
            let target = *self
                .ext_service
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if payload.model_config.account_id.is_none() {
                payload.model_config.account_id = Some("cli-acct".to_owned());
            }
            payload.external_loop_service = Some(target.to_owned());
            encode(&payload)
        })
    }
}

#[test]
fn pre_turn_external_loop_service_runs_turn_and_persists_transcript() {
    let host = ExternalHost::default();
    host.set_answer("done from external loop");

    let res = block_on(driver::run_turn(&host, request(4, None))).expect("turn");
    assert_eq!(
        res.phase,
        LoopPhase::Completed {
            answer: "done from external loop".to_owned()
        }
    );
    assert!(requests(&host.fake).is_empty());

    let ext_reqs = host.ext_requests.lock().unwrap();
    assert_eq!(ext_reqs.len(), 1);
    assert_eq!(ext_reqs[0].prompt, "hello");
    assert!(ext_reqs[0].fresh);
    assert_eq!(
        ext_reqs[0].model_config.account_id.as_deref(),
        Some("cli-acct")
    );
    assert!(
        ext_reqs[0]
            .system_prompt
            .as_deref()
            .is_some_and(|text| text.starts_with("You are Nacho"))
    );

    let checkpoint = stored_checkpoint(&host.fake);
    assert_eq!(checkpoint.messages.last().unwrap().role, "assistant");
    assert_eq!(
        checkpoint.messages.last().unwrap().content,
        "done from external loop"
    );

    let events = host.fake.events.lock().unwrap();
    assert!(events.iter().any(|(kind, _)| kind == "user_message"));
    assert!(events.iter().any(|(kind, payload)| {
        kind == "assistant_message" && payload["content"] == json!("done from external loop")
    }));
}

fn dispatch_clear(host: &ExternalHost) -> ClearRes {
    decode(
        block_on(api::dispatch(
            host,
            services::LOOP,
            "clear",
            json!({ "session_id": "session" }),
        ))
        .expect("clear"),
    )
    .expect("clear res")
}

#[test]
fn audio_only_turn_reaches_external_agent_and_history() {
    let host = ExternalHost::default();
    host.set_answer("reply");
    let mut req = request(4, None);
    req.supports_audio = Some(true);
    req.supports_vision = Some(false);
    req.prompt.clear();
    req.audio.push(nacho_contracts::llm::AudioAttachment {
            id: "voice".into(),
            name: "Voice message".into(),
            mime_type: "audio/wav".into(),
            size_bytes: 4,
            data_base64: "UklGRg==".into(),
            duration_ms: 10,
        });
    block_on(driver::run_turn(&host, req.clone())).expect("turn");
    assert_eq!(host.ext_requests.lock().unwrap()[0].audio, req.audio);
    assert!(host.fake.events.lock().unwrap().iter().any(|(kind, payload)| {
        kind == "user_message" && payload["audio"][0]["id"] == "voice"
    }));
    req.supports_audio = Some(false);
    assert!(block_on(driver::run_turn(&host, req)).is_err());
    assert_eq!(host.ext_requests.lock().unwrap().len(), 1);
}

#[test]
fn external_turn_only_forwards_inline_bytes_to_vision_models() {
    let host = ExternalHost::default();
    host.set_answer("reply");
    for vision in [true, false] {
        let mut req = request(4, None);
        req.supports_vision = Some(vision);
        req.images.push(nacho_contracts::llm::ImageAttachment {
            id: "att_1".into(),
            name: "shot.png".into(),
            mime_type: "image/png".into(),
            size_bytes: 8,
            data_base64: "iVBORw0KGgo=".into(),
        });
        block_on(driver::run_turn(&host, req)).expect("turn");
    }
    let requests = host.ext_requests.lock().unwrap();
    assert_eq!(requests[0].prompt, "hello");
    assert_eq!(requests[0].images[0].data_base64, "iVBORw0KGgo=");
    assert_eq!(requests[1].prompt, "hello\n[image omitted]");
    assert!(requests[1].images.is_empty());
    let events = host.fake.events.lock().unwrap();
    let previews = events
        .iter()
        .filter(|(kind, payload)| kind == "user_message" && payload["images"][0]["id"] == "att_1")
        .count();
    assert_eq!(previews, 2);
}

#[test]
fn external_turn_sets_fresh_flag_across_turns_and_clear() {
    let host = ExternalHost::default();
    host.set_answer("reply");

    block_on(driver::run_turn(&host, request(4, None))).expect("turn 1");
    block_on(driver::run_turn(&host, request(4, None))).expect("turn 2");
    assert!(dispatch_clear(&host).cleared);
    block_on(driver::run_turn(&host, request(4, None))).expect("turn 3");

    let reqs = host.ext_requests.lock().unwrap();
    let flags: Vec<bool> = reqs.iter().map(|req| req.fresh).collect();
    let has_system: Vec<bool> = reqs.iter().map(|req| req.system_prompt.is_some()).collect();
    assert_eq!(flags, vec![true, false, true]);
    assert_eq!(has_system, vec![true, false, true]);
}

#[test]
fn external_turn_rejects_zero_step_budget() {
    let host = ExternalHost::default();
    host.set_answer("should not run");

    let error = block_on(driver::run_turn(&host, request(4, Some(0)))).unwrap_err();
    assert_eq!(error.code, "unsupported_step_budget");
    assert!(host.ext_requests.lock().unwrap().is_empty());
    assert!(host.fake.checkpoint.lock().unwrap().is_none());
}

#[test]
fn external_loop_error_marks_failed_and_emits_error_code() {
    let host = ExternalHost::default();
    host.set_error("auth_expired", "token expired");

    let res = block_on(driver::run_turn(&host, request(4, None))).expect("turn");
    assert_eq!(
        res.phase,
        LoopPhase::Failed {
            error: "token expired".to_owned()
        }
    );
    let done = host.fake.done_events.lock().unwrap();
    assert_eq!(done.len(), 1);
    assert_eq!(done[0]["error_code"], json!("auth_expired"));
    assert_eq!(done[0]["account_id"], json!("cli-acct"));
}

#[test]
fn cancel_turn_mid_turn_emits_cancel_requested_and_stops_external_turn() {
    let host = ExternalHost {
        hold_external: AtomicBool::new(true),
        ..Default::default()
    };
    host.set_answer("late answer");

    let mut turn = std::pin::pin!(driver::run_turn(&host, request(4, None)));
    let mut context = Context::from_waker(Waker::noop());
    assert!(matches!(turn.as_mut().poll(&mut context), Poll::Pending));
    assert_eq!(host.paused.load(Ordering::Relaxed), 1);

    let _ = block_on(api::dispatch(
        &host,
        services::LOOP,
        "cancel_turn",
        json!({ "session_id": "session" }),
    ))
    .expect("cancel");
    assert_eq!(
        host.cancel_events.lock().unwrap().as_slice(),
        &[json!({ "session_id": "session", "turn_id": 1 })]
    );
    host.release.notify_one();

    let res = block_on(turn).expect("turn ends");
    assert_eq!(
        res.phase,
        LoopPhase::Completed {
            answer: "Stopped.".to_owned()
        }
    );
    assert_eq!(res.steps_executed, 1);
    assert_eq!(
        event_kinds(&host.fake)
            .iter()
            .filter(|kind| *kind == "cancelled")
            .count(),
        1
    );
}

#[test]
fn cancel_before_external_dispatch_skips_service_and_stops() {
    let host = ExternalHost::default();
    *host.hold_topic.lock().unwrap() = Some(topics::AGENT_THINKING);
    host.set_answer("should not run");

    let mut turn = std::pin::pin!(driver::run_turn(&host, request(4, None)));
    let mut context = Context::from_waker(Waker::noop());
    assert!(matches!(turn.as_mut().poll(&mut context), Poll::Pending));
    assert_eq!(host.paused.load(Ordering::Relaxed), 1);

    let _ = block_on(api::dispatch(
        &host,
        services::LOOP,
        "cancel_turn",
        json!({ "session_id": "session" }),
    ))
    .expect("cancel");
    host.release.notify_one();

    let res = block_on(turn).expect("turn ends");
    assert_eq!(
        res.phase,
        LoopPhase::Completed {
            answer: "Stopped.".to_owned()
        }
    );
    assert_eq!(res.steps_executed, 0);
    assert!(host.ext_requests.lock().unwrap().is_empty());
    assert_eq!(
        event_kinds(&host.fake)
            .iter()
            .filter(|kind| *kind == "cancelled")
            .count(),
        1
    );
}

#[test]
fn resume_after_interrupted_external_turn_fails_without_dispatch_and_clear_recovers() {
    let host = ExternalHost {
        hold_external: AtomicBool::new(true),
        ..Default::default()
    };
    host.set_answer("fresh answer");

    {
        let mut turn = std::pin::pin!(driver::run_turn(&host, request(4, None)));
        let mut context = Context::from_waker(Waker::noop());
        assert!(matches!(turn.as_mut().poll(&mut context), Poll::Pending));
        let busy = block_on(driver::resume(
            &host,
            ResumeReq {
                session_id: "session".to_owned(),
                step_budget: None,
            },
        ))
        .unwrap_err();
        assert_eq!(busy.code, "session_busy");
    }

    host.hold_external.store(false, Ordering::Relaxed);
    host.ext_requests.lock().unwrap().clear();
    block_on(store::reset_stale_running(&host));

    let resumed = block_on(driver::resume(
        &host,
        ResumeReq {
            session_id: "session".to_owned(),
            step_budget: None,
        },
    ))
    .expect("resume");
    assert_eq!(
        resumed.phase,
        LoopPhase::Failed {
            error: "external turn interrupted and cannot be resumed".to_owned()
        }
    );
    assert_eq!(resumed.steps_executed, 0);
    assert!(requests(&host.fake).is_empty());
    assert!(host.ext_requests.lock().unwrap().is_empty());
    assert_eq!(
        host.fake.done_events.lock().unwrap()[0]["error_code"],
        json!("external_turn_interrupted")
    );

    assert!(dispatch_clear(&host).cleared);
    assert_eq!(stored_checkpoint(&host.fake).phase, LoopPhase::Idle);

    let fresh = block_on(driver::run_turn(&host, request(4, None))).expect("fresh turn");
    assert_eq!(
        fresh.phase,
        LoopPhase::Completed {
            answer: "fresh answer".to_owned()
        }
    );
}

fn dispatch_steer(host: &ExternalHost, content: &str) -> Value {
    block_on(api::dispatch(
        host,
        services::LOOP,
        "steer",
        json!({ "session_id": "session", "content": content }),
    ))
    .expect("steer")
}

fn user_messages(host: &ExternalHost) -> Vec<String> {
    host.fake
        .events
        .lock()
        .unwrap()
        .iter()
        .filter(|(kind, _)| kind == "user_message")
        .filter_map(|(_, payload)| payload["content"].as_str().map(str::to_owned))
        .collect()
}

#[test]
fn queued_automation_keeps_attribution_when_an_external_turn_drains_it() {
    let host = ExternalHost {
        hold_external: AtomicBool::new(true),
        ..Default::default()
    };
    host.set_answer("done");
    let mut turn = std::pin::pin!(driver::run_turn(&host, request(4, None)));
    let mut context = Context::from_waker(Waker::noop());
    assert!(matches!(turn.as_mut().poll(&mut context), Poll::Pending));
    let source = json!({"id":"a","kind":"listener","name":"Review","event":"pull_request"});
    let input = json!({"session_id":"session","content":"Review #9","automation":source});
    block_on(api::dispatch(&host, services::LOOP, "steer", input)).unwrap();
    host.hold_external.store(false, Ordering::Relaxed);
    host.release.notify_one();
    assert_eq!(block_on(turn).unwrap().turn_id, 2);
    let events = host.fake.events.lock().unwrap();
    let prompts: Vec<_> = events.iter().filter(|(kind, _)| kind == "user_message").collect();
    assert!(prompts[0].1.get("automation").is_none());
    assert_eq!(prompts[1].1["automation"], source);
    assert_eq!(host.ext_requests.lock().unwrap()[1].prompt, "Review #9");
}

#[test]
fn steer_while_external_turn_runs_is_queued_and_delivered_as_follow_up() {
    let host = ExternalHost {
        hold_external: AtomicBool::new(true),
        ..Default::default()
    };
    host.set_answer("external done");

    let mut turn = std::pin::pin!(driver::run_turn(&host, request(4, None)));
    let mut context = Context::from_waker(Waker::noop());
    assert!(matches!(turn.as_mut().poll(&mut context), Poll::Pending));

    let steer = dispatch_steer(&host, "follow up while busy");
    assert_eq!(steer["queued"], 1);

    host.hold_external.store(false, Ordering::Relaxed);
    host.release.notify_one();
    let ext_res = block_on(turn).expect("external turn");
    assert_eq!(
        ext_res.phase,
        LoopPhase::Completed {
            answer: "external done".to_owned()
        }
    );
    assert_eq!(ext_res.turn_id, 2);
    let ext_reqs = host.ext_requests.lock().unwrap();
    assert_eq!(ext_reqs.len(), 2);
    assert_eq!(ext_reqs[0].prompt, "hello");
    assert!(ext_reqs[0].fresh);
    assert_eq!(ext_reqs[1].prompt, "follow up while busy");
    assert!(!ext_reqs[1].fresh);
    drop(ext_reqs);
    assert_eq!(user_messages(&host), ["hello", "follow up while busy"]);
    assert_eq!(host.fake.done_events.lock().unwrap().len(), 2);
    assert!(
        block_on(store::take_next_steer(&host, "session"))
            .unwrap()
            .is_none()
    );
}

fn apply_followup(host: &ExternalHost, op: Value) -> Value {
    block_on(api::dispatch(
        host,
        services::LOOP,
        "followups_apply",
        json!({ "session_id": "session", "op": op }),
    ))
    .expect("followups_apply")
}

#[test]
fn queued_followup_runs_after_external_turn_keeps_session() {
    let host = ExternalHost {
        hold_external: AtomicBool::new(true),
        ..Default::default()
    };
    host.set_answer("external done");
    let mut turn = std::pin::pin!(driver::run_turn(&host, request(4, None)));
    let mut context = Context::from_waker(Waker::noop());
    assert!(matches!(turn.as_mut().poll(&mut context), Poll::Pending));
    apply_followup(
        &host,
        json!({ "op": "add", "mode": "queue", "content": "queued next" }),
    );
    host.hold_external.store(false, Ordering::Relaxed);
    host.release.notify_one();
    let res = block_on(turn).expect("turn");
    assert_eq!(res.turn_id, 2);
    let ext_reqs = host.ext_requests.lock().unwrap();
    assert_eq!(ext_reqs.len(), 2);
    assert_eq!(ext_reqs[0].prompt, "hello");
    assert_eq!(ext_reqs[1].prompt, "queued next");
    assert!(ext_reqs[0].fresh);
    assert!(!ext_reqs[1].fresh);
    drop(ext_reqs);
    assert_eq!(user_messages(&host), ["hello", "queued next"]);
}

#[test]
fn interrupt_while_external_turn_runs_replaces_and_keeps_session() {
    let host = ExternalHost {
        hold_external: AtomicBool::new(true),
        ..Default::default()
    };
    host.set_answer("external done");
    let mut turn = std::pin::pin!(driver::run_turn(&host, request(4, None)));
    let mut context = Context::from_waker(Waker::noop());
    assert!(matches!(turn.as_mut().poll(&mut context), Poll::Pending));
    let applied = apply_followup(
        &host,
        json!({ "op": "add", "mode": "interrupt", "content": "replace now" }),
    );
    assert_eq!(applied["items"][0]["content"], "replace now");
    assert_eq!(
        host.cancel_events.lock().unwrap().as_slice(),
        &[json!({ "session_id": "session", "turn_id": 1 })]
    );
    host.hold_external.store(false, Ordering::Relaxed);
    host.release.notify_one();
    let res = block_on(turn).expect("turn");
    assert_eq!(res.turn_id, 2);
    let ext_reqs = host.ext_requests.lock().unwrap();
    assert_eq!(ext_reqs.len(), 2);
    assert_eq!(ext_reqs[0].prompt, "hello");
    assert_eq!(ext_reqs[1].prompt, "replace now");
    assert!(ext_reqs[0].fresh);
    assert!(!ext_reqs[1].fresh);
    drop(ext_reqs);
    assert!(event_kinds(&host.fake).iter().any(|kind| kind == "cancelled"));
    assert_eq!(user_messages(&host), ["hello", "replace now"]);
}

#[test]
fn multiple_steers_while_external_turn_runs_are_delivered_in_order() {
    let host = ExternalHost {
        hold_external: AtomicBool::new(true),
        ..Default::default()
    };
    host.set_answer("external done");

    let mut turn = std::pin::pin!(driver::run_turn(&host, request(4, None)));
    let mut context = Context::from_waker(Waker::noop());
    assert!(matches!(turn.as_mut().poll(&mut context), Poll::Pending));

    assert_eq!(dispatch_steer(&host, "first follow up")["queued"], 1);
    assert_eq!(dispatch_steer(&host, "second follow up")["queued"], 2);

    host.hold_external.store(false, Ordering::Relaxed);
    host.release.notify_one();
    let ext_res = block_on(turn).expect("external turn");
    assert_eq!(ext_res.turn_id, 3);
    let prompts: Vec<String> = host
        .ext_requests
        .lock()
        .unwrap()
        .iter()
        .map(|req| req.prompt.clone())
        .collect();
    assert_eq!(prompts, ["hello", "first follow up", "second follow up"]);
    assert_eq!(
        user_messages(&host),
        ["hello", "first follow up", "second follow up"]
    );
}

#[test]
fn denied_turn_neither_persists_nor_dispatches_external_service() {
    let host = ExternalHost {
        fake: FakeHost {
            user_append_fails: true.into(),
            ..Default::default()
        },
        ..Default::default()
    };
    *host.fake.pre_turn_override.lock().unwrap() =
        Some((model_config(), Some("no accounts".to_owned())));
    let error = block_on(driver::run_turn(&host, request(4, None))).unwrap_err();
    assert_eq!(error.code, "append_failed");
    let resumed = block_on(driver::resume(
        &host,
        ResumeReq {
            session_id: "session".to_owned(),
            step_budget: None,
        },
    ))
    .unwrap();
    assert_eq!(
        resumed.phase,
        LoopPhase::Failed {
            error: "no accounts".to_owned()
        }
    );
    assert_eq!(resumed.steps_executed, 0);
    assert!(requests(&host.fake).is_empty());
    assert!(host.ext_requests.lock().unwrap().is_empty());
}

#[test]
fn clear_and_compact_work_after_external_turns() {
    let host = ExternalHost::default();
    host.set_answer("external reply");

    let res = block_on(driver::run_turn(&host, request(4, None))).expect("turn");
    assert_eq!(
        res.phase,
        LoopPhase::Completed {
            answer: "external reply".to_owned()
        }
    );

    let compacted: CompactRes = decode(
        block_on(api::dispatch(
            &host,
            services::LOOP,
            "compact",
            json!({ "session_id": "session" }),
        ))
        .expect("compact"),
    )
    .expect("compact res");
    assert!(!compacted.compacted);
    assert_eq!(compacted.messages_before, 3);
    assert_eq!(compacted.messages_after, 3);

    assert!(dispatch_clear(&host).cleared);
    let checkpoint = stored_checkpoint(&host.fake);
    assert_eq!(checkpoint.phase, LoopPhase::Idle);
    assert!(checkpoint.messages.is_empty());
}

#[test]
fn admitted_native_turn_append_failure_recovers_via_resume() {
    let host = ExternalHost::default();
    host.route_external.store(false, Ordering::Relaxed);
    *host.fake.user_append_fails.lock().unwrap() = true;
    host.fake
        .completions
        .lock()
        .unwrap()
        .push_back(response("recovered native", Vec::new()));

    let error = block_on(driver::run_turn(&host, request(4, None))).unwrap_err();
    assert_eq!(error.code, "append_failed");
    assert!(!block_on(store::status(&host, "session")).unwrap().running);

    *host.fake.user_append_fails.lock().unwrap() = false;
    let resumed = block_on(driver::resume(
        &host,
        ResumeReq {
            session_id: "session".to_owned(),
            step_budget: None,
        },
    ))
    .expect("resume");
    assert_eq!(
        resumed.phase,
        LoopPhase::Completed {
            answer: "recovered native".to_owned()
        }
    );
}

fn request_with_account(account_id: &str) -> nacho_contracts::agent::RunTurnReq {
    let mut req = request(4, None);
    req.model_config.account_id = Some(account_id.to_owned());
    req
}

#[test]
fn external_turn_sets_fresh_after_clear_and_intervening_native_turn() {
    let host = ExternalHost::default();
    host.set_answer("external reply");

    block_on(driver::run_turn(&host, request_with_account("cli-acct"))).expect("external 1");
    assert!(dispatch_clear(&host).cleared);

    host.route_external.store(false, Ordering::Relaxed);
    host.fake
        .completions
        .lock()
        .unwrap()
        .push_back(response("native reply", Vec::new()));
    let native =
        block_on(driver::run_turn(&host, request_with_account("cli-acct"))).expect("native turn");
    assert_eq!(
        native.phase,
        LoopPhase::Completed {
            answer: "native reply".to_owned()
        }
    );

    host.route_external.store(true, Ordering::Relaxed);
    block_on(driver::run_turn(&host, request_with_account("cli-acct"))).expect("external 2");

    let reqs = host.ext_requests.lock().unwrap();
    let flags: Vec<bool> = reqs.iter().map(|req| req.fresh).collect();
    let has_system: Vec<bool> = reqs.iter().map(|req| req.system_prompt.is_some()).collect();
    assert_eq!(flags, vec![true, true]);
    assert_eq!(has_system, vec![true, true]);
}

#[test]
fn external_turn_switches_service_with_same_config_as_fresh() {
    let host = ExternalHost::default();
    host.set_answer("reply");

    block_on(driver::run_turn(&host, request_with_account("cli-acct"))).expect("service a");
    *host.ext_service.lock().unwrap() = EXT_SERVICE_B;
    block_on(driver::run_turn(&host, request_with_account("cli-acct"))).expect("service b 1");
    block_on(driver::run_turn(&host, request_with_account("cli-acct"))).expect("service b 2");

    let reqs = host.ext_requests.lock().unwrap();
    let flags: Vec<bool> = reqs.iter().map(|req| req.fresh).collect();
    let has_system: Vec<bool> = reqs.iter().map(|req| req.system_prompt.is_some()).collect();
    assert_eq!(flags, vec![true, true, false]);
    assert_eq!(has_system, vec![true, true, false]);
}

#[test]
fn stop_during_append_user_turn_prevents_external_dispatch() {
    let host = ExternalHost::default();
    *host.hold_call.lock().unwrap() = Some((services::SESSION, "append_event"));
    host.set_answer("should not run");

    let mut turn = std::pin::pin!(driver::run_turn(&host, request(4, None)));
    let mut context = Context::from_waker(Waker::noop());
    assert!(matches!(turn.as_mut().poll(&mut context), Poll::Pending));
    assert_eq!(host.paused.load(Ordering::Relaxed), 1);
    assert!(block_on(store::status(&host, "session")).unwrap().running);

    assert_eq!(dispatch_steer(&host, "nope")["queued"], 1);

    let _ = block_on(api::dispatch(
        &host,
        services::LOOP,
        "cancel_turn",
        json!({ "session_id": "session" }),
    ))
    .expect("cancel");
    host.release.notify_one();

    let res = block_on(turn).expect("turn ends");
    assert_eq!(
        res.phase,
        LoopPhase::Completed {
            answer: "Stopped.".to_owned()
        }
    );
    assert_eq!(res.steps_executed, 0);
    assert!(host.ext_requests.lock().unwrap().is_empty());
    assert!(
        block_on(store::take_next_steer(&host, "session"))
            .unwrap()
            .is_none()
    );
    assert!(!block_on(store::status(&host, "session")).unwrap().running);
}

#[test]
fn external_turn_sets_fresh_after_clear_and_pre_dispatch_stop() {
    let host = ExternalHost::default();
    host.set_answer("external reply");

    block_on(driver::run_turn(&host, request(4, None))).expect("external 1");
    assert!(dispatch_clear(&host).cleared);

    *host.hold_topic.lock().unwrap() = Some(topics::AGENT_THINKING);
    let mut stopped_turn = std::pin::pin!(driver::run_turn(&host, request(4, None)));
    let mut context = Context::from_waker(Waker::noop());
    assert!(matches!(
        stopped_turn.as_mut().poll(&mut context),
        Poll::Pending
    ));
    let _ = block_on(api::dispatch(
        &host,
        services::LOOP,
        "cancel_turn",
        json!({ "session_id": "session" }),
    ))
    .expect("cancel");
    host.release.notify_one();
    let stopped = block_on(stopped_turn).expect("stopped turn");
    assert_eq!(
        stopped.phase,
        LoopPhase::Completed {
            answer: "Stopped.".to_owned()
        }
    );

    *host.hold_topic.lock().unwrap() = None;
    block_on(driver::run_turn(&host, request(4, None))).expect("external 2");

    let flags: Vec<bool> = host
        .ext_requests
        .lock()
        .unwrap()
        .iter()
        .map(|req| req.fresh)
        .collect();
    assert_eq!(flags, vec![true, true]);
}

#[test]
fn steer_queued_during_external_completion_finalization_runs_follow_up() {
    let host = ExternalHost::default();
    host.set_answer("external done");
    *host.hold_topic.lock().unwrap() = Some(topics::AGENT_DONE);

    let mut turn = std::pin::pin!(driver::run_turn(&host, request(4, None)));
    let mut context = Context::from_waker(Waker::noop());
    assert!(matches!(turn.as_mut().poll(&mut context), Poll::Pending));
    assert_eq!(host.fake.done_events.lock().unwrap().len(), 1);
    assert!(block_on(store::status(&host, "session")).unwrap().running);

    assert_eq!(dispatch_steer(&host, "queued during done")["queued"], 1);

    *host.hold_topic.lock().unwrap() = None;
    host.release.notify_one();
    let res = block_on(turn).expect("completed turn");
    assert_eq!(
        res.phase,
        LoopPhase::Completed {
            answer: "external done".to_owned()
        }
    );
    assert_eq!(res.turn_id, 2);
    let ext_reqs = host.ext_requests.lock().unwrap();
    assert_eq!(ext_reqs.len(), 2);
    assert_eq!(ext_reqs[1].prompt, "queued during done");
    drop(ext_reqs);
    assert_eq!(user_messages(&host), ["hello", "queued during done"]);
}

#[test]
fn steer_queued_during_external_failure_finalization_runs_follow_up() {
    let host = ExternalHost::default();
    host.set_error("auth_expired", "token expired");
    *host.hold_topic.lock().unwrap() = Some(topics::AGENT_DONE);

    let mut turn = std::pin::pin!(driver::run_turn(&host, request(4, None)));
    let mut context = Context::from_waker(Waker::noop());
    assert!(matches!(turn.as_mut().poll(&mut context), Poll::Pending));
    assert!(block_on(store::status(&host, "session")).unwrap().running);

    assert_eq!(dispatch_steer(&host, "queued during failure")["queued"], 1);

    *host.hold_topic.lock().unwrap() = None;
    host.release.notify_one();
    let res = block_on(turn).expect("failed turn");
    assert_eq!(
        res.phase,
        LoopPhase::Failed {
            error: "token expired".to_owned()
        }
    );
    assert_eq!(res.turn_id, 2);
    let ext_reqs = host.ext_requests.lock().unwrap();
    assert_eq!(ext_reqs.len(), 2);
    assert_eq!(ext_reqs[1].prompt, "queued during failure");
    drop(ext_reqs);
    let done = host.fake.done_events.lock().unwrap();
    assert_eq!(done.len(), 2);
    assert_eq!(done[1]["error_code"], json!("auth_expired"));
    assert_eq!(user_messages(&host), ["hello", "queued during failure"]);
}

#[test]
fn steer_queued_during_external_cancel_finalization_runs_follow_up() {
    let host = ExternalHost::default();
    host.set_answer("follow up answer");
    *host.hold_topic.lock().unwrap() = Some(topics::AGENT_THINKING);

    let mut turn = std::pin::pin!(driver::run_turn(&host, request(4, None)));
    let mut context = Context::from_waker(Waker::noop());
    assert!(matches!(turn.as_mut().poll(&mut context), Poll::Pending));

    let _ = block_on(api::dispatch(
        &host,
        services::LOOP,
        "cancel_turn",
        json!({ "session_id": "session" }),
    ))
    .expect("cancel");
    host.paused.store(0, Ordering::Relaxed);
    *host.hold_topic.lock().unwrap() = Some(topics::AGENT_DONE);
    host.release.notify_one();
    assert!(matches!(turn.as_mut().poll(&mut context), Poll::Pending));
    assert!(block_on(store::status(&host, "session")).unwrap().running);

    assert_eq!(dispatch_steer(&host, "queued during cancel")["queued"], 1);

    *host.hold_topic.lock().unwrap() = None;
    host.release.notify_one();
    let res = block_on(turn).expect("cancelled turn");
    assert_eq!(
        res.phase,
        LoopPhase::Completed {
            answer: "follow up answer".to_owned()
        }
    );
    assert_eq!(res.turn_id, 2);
    let ext_reqs = host.ext_requests.lock().unwrap();
    assert_eq!(ext_reqs.len(), 1);
    assert_eq!(ext_reqs[0].prompt, "queued during cancel");
    drop(ext_reqs);
    assert!(
        event_kinds(&host.fake)
            .iter()
            .any(|kind| kind == "cancelled")
    );
    assert_eq!(user_messages(&host), ["hello", "queued during cancel"]);
}

#[test]
fn compact_returns_busy_for_pending_external_checkpoint() {
    let host = ExternalHost {
        hold_external: AtomicBool::new(true),
        ..Default::default()
    };
    {
        let mut turn = std::pin::pin!(driver::run_turn(&host, request(4, None)));
        let mut context = Context::from_waker(Waker::noop());
        assert!(matches!(turn.as_mut().poll(&mut context), Poll::Pending));
    }
    block_on(store::reset_stale_running(&host));
    assert_eq!(
        stored_checkpoint(&host.fake).phase,
        LoopPhase::PendingExternal {
            service: EXT_SERVICE.to_owned(),
        }
    );
    let compact_err = block_on(api::dispatch(
        &host,
        services::LOOP,
        "compact",
        json!({ "session_id": "session" }),
    ))
    .unwrap_err();
    assert_eq!(compact_err.code, "session_busy");
}

#[test]
fn empty_external_answer_skips_assistant_message_in_checkpoint_and_log() {
    let host = ExternalHost::default();
    host.set_answer("   ");

    let res = block_on(driver::run_turn(&host, request(4, None))).expect("turn");
    assert_eq!(
        res.phase,
        LoopPhase::Completed {
            answer: "   ".to_owned()
        }
    );
    let checkpoint = stored_checkpoint(&host.fake);
    assert!(
        checkpoint
            .messages
            .iter()
            .all(|msg| msg.role != "assistant")
    );
    let events = host.fake.events.lock().unwrap();
    assert!(events.iter().all(|(kind, _)| kind != "assistant_message"));
}

fn request_with_config(
    provider: &str,
    model: &str,
    account_id: &str,
) -> nacho_contracts::agent::RunTurnReq {
    let mut req = request(4, None);
    req.model_config.provider = provider.to_owned();
    req.model_config.model = model.to_owned();
    req.model_config.account_id = Some(account_id.to_owned());
    req
}

#[test]
fn external_turn_same_service_config_changes_force_fresh() {
    let host = ExternalHost::default();
    host.set_answer("reply");

    let turns = [
        ("provider-a", "model-1", "acct-1"),
        ("provider-a", "model-1", "acct-1"),
        ("provider-a", "model-1", "acct-2"),
        ("provider-a", "model-1", "acct-2"),
        ("provider-b", "model-1", "acct-2"),
        ("provider-b", "model-1", "acct-2"),
        ("provider-b", "model-2", "acct-2"),
        ("provider-b", "model-2", "acct-2"),
    ];
    for (provider, model, account_id) in turns {
        block_on(driver::run_turn(
            &host,
            request_with_config(provider, model, account_id),
        ))
        .expect("external turn");
    }

    let reqs = host.ext_requests.lock().unwrap();
    let expected = vec![true, false, true, false, true, false, true, false];
    let flags: Vec<bool> = reqs.iter().map(|req| req.fresh).collect();
    let has_system: Vec<bool> = reqs.iter().map(|req| req.system_prompt.is_some()).collect();
    assert_eq!(flags, expected);
    assert_eq!(has_system, expected);
    for (req, is_fresh) in reqs.iter().zip(expected) {
        if is_fresh {
            assert!(
                req.system_prompt
                    .as_deref()
                    .is_some_and(|text| text.starts_with("You are Nacho"))
            );
        }
    }
}

#[test]
fn late_external_answer_cannot_replace_a_recovered_terminal_checkpoint() {
    let host = ExternalHost {
        hold_external: AtomicBool::new(true),
        ..Default::default()
    };
    host.set_answer("late");
    let mut turn = std::pin::pin!(driver::run_turn(&host, request(4, None)));
    let mut context = Context::from_waker(Waker::noop());
    assert!(matches!(turn.as_mut().poll(&mut context), Poll::Pending));
    block_on(store::reset_stale_running(&host));
    let recovered = block_on(driver::resume(
        &host,
        ResumeReq {
            session_id: "session".to_owned(),
            step_budget: None,
        },
    ))
    .unwrap();
    host.release.notify_one();
    let stale = block_on(turn).expect("stale external turn should settle quietly");
    assert_eq!(stale.phase, recovered.phase);
    assert_eq!(stored_checkpoint(&host.fake).phase, recovered.phase);
    assert_eq!(host.fake.done_events.lock().unwrap().len(), 1);
}

#[test]
fn external_turn_records_context_usage_and_emits_context_updated_event() {
    let host = ExternalHost::default();
    *host.ext_reply.lock().unwrap() = Some(Ok(ExternalTurnRes {
        answer: "done".to_owned(),
        prompt_tokens: Some(40_667),
        context_window: Some(131_072),
    }));
    block_on(driver::run_turn(&host, request(4, None))).expect("external turn");
    let checkpoint = stored_checkpoint(&host.fake);
    assert_eq!(
        checkpoint.prompt_usage.map(|u| u.prompt_tokens),
        Some(40_667)
    );
    assert_eq!(checkpoint.context_window, Some(131_072));
    let events = host.fake.events.lock().unwrap();
    assert!(events.iter().any(|(kind, payload)| {
        kind == "context_updated"
            && payload["prompt_tokens"] == 40_667
            && payload["context_window"] == 131_072
    }));
}

#[test]
fn follow_up_external_turn_preserves_learned_context_window_on_same_model() {
    let host = ExternalHost::default();
    *host.ext_reply.lock().unwrap() = Some(Ok(ExternalTurnRes {
        answer: "turn 1".to_owned(),
        prompt_tokens: Some(40_000),
        context_window: Some(200_000),
    }));
    block_on(driver::run_turn(&host, request(4, None))).expect("turn 1");
    *host.ext_reply.lock().unwrap() = Some(Ok(ExternalTurnRes {
        answer: "turn 2".to_owned(),
        prompt_tokens: Some(55_000),
        context_window: None,
    }));
    block_on(driver::run_turn(&host, request(4, None))).expect("turn 2");
    let checkpoint = stored_checkpoint(&host.fake);
    assert_eq!(
        checkpoint.prompt_usage.map(|u| u.prompt_tokens),
        Some(55_000)
    );
    assert_eq!(checkpoint.context_window, Some(200_000));
    let events = host.fake.events.lock().unwrap();
    assert!(events.iter().any(|(kind, payload)| {
        kind == "context_updated"
            && payload["prompt_tokens"] == 55_000
            && payload["context_window"] == 200_000
    }));
}

#[test]
fn non_terminal_turn_leaves_queued_steer_for_resume() {
    let host = ExternalHost {
        route_external: AtomicBool::new(false),
        ..Default::default()
    };
    host.fake.completions.lock().unwrap().push_back(response(
        "",
        vec![nacho_contracts::llm::ToolCall {
            id: "call-1".to_owned(),
            name: "code_exec".to_owned(),
            arguments: r#"{"code":"echo hi"}"#.to_owned(),
        }],
    ));
    *host.hold_call.lock().unwrap() = Some((services::LLM, "complete"));

    let mut turn = std::pin::pin!(driver::run_turn(&host, request(4, Some(1))));
    let mut context = Context::from_waker(Waker::noop());
    assert!(matches!(turn.as_mut().poll(&mut context), Poll::Pending));

    assert_eq!(dispatch_steer(&host, "wait until done")["queued"], 1);

    *host.hold_call.lock().unwrap() = None;
    host.release.notify_one();
    let res = block_on(turn).expect("stepped turn");
    assert_eq!(res.turn_id, 1);
    assert!(matches!(res.phase, LoopPhase::PendingExec { .. }));
    let queued = block_on(store::take_next_steer(&host, "session"))
        .unwrap()
        .expect("steer must stay queued while turn is non-terminal");
    assert_eq!(queued.content, "wait until done");
}

#[test]
fn steer_queued_during_resumed_external_turn_runs_follow_up() {
    let host = ExternalHost {
        hold_external: AtomicBool::new(true),
        ..Default::default()
    };
    host.set_answer("resumed follow up");
    {
        let mut turn = std::pin::pin!(driver::run_turn(&host, request(4, None)));
        let mut context = Context::from_waker(Waker::noop());
        assert!(matches!(turn.as_mut().poll(&mut context), Poll::Pending));
    }
    block_on(store::reset_stale_running(&host));
    host.hold_external.store(false, Ordering::Relaxed);
    host.paused.store(0, Ordering::Relaxed);
    *host.hold_call.lock().unwrap() = Some((EXT_SERVICE, "resume_external_turn"));

    let mut resumed = std::pin::pin!(driver::resume(
        &host,
        ResumeReq {
            session_id: "session".to_owned(),
            step_budget: None,
        },
    ));
    let mut context = Context::from_waker(Waker::noop());
    assert!(matches!(resumed.as_mut().poll(&mut context), Poll::Pending));

    assert_eq!(dispatch_steer(&host, "after resume")["queued"], 1);

    *host.hold_call.lock().unwrap() = None;
    host.release.notify_one();
    let res = block_on(resumed).expect("resumed turn");
    assert_eq!(res.turn_id, 2);
    assert_eq!(
        res.phase,
        LoopPhase::Completed {
            answer: "resumed follow up".to_owned()
        }
    );
    assert_eq!(user_messages(&host), ["hello", "after resume"]);
}

#[test]
fn interrupt_during_admission_skips_dispatch_then_drains_fifo_once() {
    let host = ExternalHost::default();
    *host.hold_topic.lock().unwrap() = Some(topics::AGENT_PRE_TURN);
    let mut turn = std::pin::pin!(driver::run_turn(&host, request(4, None)));
    let mut context = Context::from_waker(Waker::noop());
    assert!(turn.as_mut().poll(&mut context).is_pending());
    assert!(block_on(store::status(&host, "session")).unwrap().running);
    for (mode, content) in [
        ("queue", "A"),
        ("hold", "later"),
        ("queue", "B"),
        ("interrupt", "now"),
    ] {
        apply_followup(&host, json!({"op":"add","mode":mode,"content":content}));
    }
    host.release.notify_one();
    assert_eq!(block_on(turn).unwrap().turn_id, 4);
    let calls = host.ext_requests.lock().unwrap();
    let prompts: Vec<_> = calls.iter().map(|req| req.prompt.as_str()).collect();
    assert_eq!(prompts, ["now", "A", "B"]);
    assert_eq!(host.cancel_events.lock().unwrap().len(), 1);
    assert_eq!(user_messages(&host), ["hello", "now", "A", "B"]);
    let list = apply_followup(&host, json!({"op":"set_paused","paused":true}));
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    assert_eq!(list["items"][0]["content"], "later");
}

#[test]
fn concurrent_worker_enqueues_retry_a_conflicting_snapshot() {
    let host = ExternalHost::default();
    *host.hold_call.lock().unwrap() = Some((services::STORAGE, "kv_compare_put"));
    let enqueue = |content: &str| {
        crate::followups::apply(
            &host,
            decode(json!({
                "session_id":"session", "op":{"op":"add","mode":"queue","content":content}
            }))
            .unwrap(),
        )
    };
    let mut first = std::pin::pin!(enqueue("one"));
    let mut context = Context::from_waker(Waker::noop());
    assert!(first.as_mut().poll(&mut context).is_pending());
    let second = block_on(enqueue("two")).unwrap();
    host.release.notify_one();
    let result = block_on(first).unwrap();
    assert_ne!(second.item_id, result.item_id);
    assert_eq!(result.items[0].content, "two");
    assert_eq!(result.items[1].content, "one");
}

#[derive(Default)]
struct RecoveryHost {
    inner: ExternalHost,
    timers: Mutex<Vec<nacho_contracts::timer::ScheduleTimerReq>>,
    cancelled_timers: Mutex<Vec<String>>,
    resume_requests: Mutex<Vec<ExternalTurnReq>>,
    resume_replies: Mutex<Vec<Result<ExternalTurnRes, HostError>>>,
}

impl Host for RecoveryHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        Box::pin(async move {
            if service == services::TIMER && method == "schedule" {
                let req: nacho_contracts::timer::ScheduleTimerReq = decode(input)?;
                let timer_id = req.timer_id.clone().unwrap_or_else(|| "timer".into());
                let delay_ms = req.delay_ms;
                self.timers.lock().unwrap().push(req);
                return encode(&nacho_contracts::timer::ScheduleTimerRes { timer_id, delay_ms });
            }
            if service == services::TIMER && method == "cancel" {
                let req: nacho_contracts::timer::CancelTimerReq = decode(input)?;
                self.cancelled_timers.lock().unwrap().push(req.timer_id);
                return encode(&nacho_contracts::timer::CancelTimerRes { cancelled: true });
            }
            if service == EXT_SERVICE && method == "resume_external_turn" {
                self.resume_requests.lock().unwrap().push(decode(input)?);
                let reply = self
                    .resume_replies
                    .lock()
                    .unwrap()
                    .remove(0);
                return encode(&reply?);
            }
            self.inner.call(service, method, input).await
        })
    }

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<Value, HostError>> {
        self.inner.emit(topic, data)
    }
}

fn recovery_request(session_id: &str) -> nacho_contracts::agent::RunTurnReq {
    let mut req = request(4, None);
    req.session_id = session_id.to_owned();
    req
}

fn recovery_checkpoint(host: &RecoveryHost, session_id: &str) -> nacho_contracts::agent::LoopCheckpoint {
    block_on(store::load(host, session_id))
        .unwrap()
        .expect("checkpoint")
}

#[test]
fn recoverable_external_stall_schedules_alarm_and_recovers_without_duplicate_user_message() {
    let sid = "recovery-ok";
    let host = RecoveryHost::default();
    host.inner
        .set_error("http_timeout", "SSE stream stalled after 45s without data");
    host.resume_replies.lock().unwrap().push(Ok(ExternalTurnRes {
        answer: "finished after reconnect".to_owned(),
        prompt_tokens: None,
        context_window: None,
    }));

    let first = block_on(driver::run_turn(&host, recovery_request(sid))).expect("scheduled");
    assert_eq!(
        first.phase,
        LoopPhase::PendingExternal {
            service: EXT_SERVICE.to_owned()
        }
    );
    assert!(
        !event_kinds(&host.inner.fake).iter().any(|k| k == "error"),
        "recoverable stall must not emit a permanent error event"
    );
    let status = block_on(store::status(&host, sid)).unwrap();
    assert!(status.running);
    assert_eq!(
        status.detail.as_deref(),
        Some("Reconnecting to agent (retry 1/4)...")
    );
    block_on(store::reset_stale_running(&host));
    assert!(block_on(store::status(&host, sid)).unwrap().running);

    let scheduled = host.timers.lock().unwrap().clone();
    assert_eq!(scheduled.len(), 1);
    assert_eq!(scheduled[0].topic, api::EXTERNAL_RECOVERY_TOPIC);
    assert_eq!(
        scheduled[0].timer_id.as_deref(),
        Some("external-recovery:recovery-ok")
    );

    block_on(api::handle_event(
        &host,
        &scheduled[0].topic,
        scheduled[0].payload.clone(),
    ))
    .expect("recovery resume");

    let resume_reqs = host.resume_requests.lock().unwrap();
    assert_eq!(resume_reqs.len(), 1);
    assert!(resume_reqs[0].prompt.contains("hello"));
    assert_eq!(
        recovery_checkpoint(&host, sid).phase,
        LoopPhase::Completed {
            answer: "finished after reconnect".to_owned()
        }
    );
    assert!(!block_on(store::status(&host, sid)).unwrap().running);
    assert_eq!(user_messages(&host.inner), ["hello"]);
}

#[test]
fn recoverable_external_error_fails_cleanly_after_retry_budget_exhausted() {
    let sid = "recovery-exhausted";
    let host = RecoveryHost::default();
    host.inner.set_error(
        "boat_vm_ready_timeout",
        "Boat VM bx_1 did not finish stopping within 90000ms (last state: `archiving`)",
    );
    for _ in 0..4 {
        host.resume_replies
            .lock()
            .unwrap()
            .push(Err(HostError::new(
                "boat_vm_ready_timeout",
                "Boat VM bx_1 did not finish stopping within 90000ms (last state: `archiving`)",
            )));
    }

    let first = block_on(driver::run_turn(&host, recovery_request(sid))).expect("attempt 1");
    assert!(matches!(first.phase, LoopPhase::PendingExternal { .. }));

    for attempt in 1..=4 {
        let timer = host.timers.lock().unwrap().last().cloned().unwrap();
        block_on(api::handle_event(&host, &timer.topic, timer.payload)).expect("retry");
        if attempt < 4 {
            assert!(matches!(
                recovery_checkpoint(&host, sid).phase,
                LoopPhase::PendingExternal { .. }
            ));
        }
    }

    assert!(matches!(
        recovery_checkpoint(&host, sid).phase,
        LoopPhase::Failed { .. }
    ));
    assert!(!block_on(store::status(&host, sid)).unwrap().running);
    assert!(event_kinds(&host.inner.fake).iter().any(|k| k == "error"));
}

#[test]
fn cancelling_during_pending_external_recovery_stops_immediately() {
    let sid = "recovery-cancel";
    let host = RecoveryHost::default();
    host.inner
        .set_error("http_timeout", "SSE stream stalled after 45s without data");

    let first = block_on(driver::run_turn(&host, recovery_request(sid))).expect("scheduled");
    assert!(matches!(first.phase, LoopPhase::PendingExternal { .. }));
    assert!(block_on(store::status(&host, sid)).unwrap().running);

    block_on(api::dispatch(
        &host,
        services::LOOP,
        "cancel_turn",
        json!({ "session_id": sid }),
    ))
    .expect("cancel");

    assert_eq!(
        recovery_checkpoint(&host, sid).phase,
        LoopPhase::Completed {
            answer: "Stopped.".to_owned()
        }
    );
    assert!(!block_on(store::status(&host, sid)).unwrap().running);
    assert!(
        host.cancelled_timers
            .lock()
            .unwrap()
            .iter()
            .any(|id| id == "external-recovery:recovery-cancel")
    );
}
