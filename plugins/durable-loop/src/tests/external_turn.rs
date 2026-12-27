#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use nacho_contracts::agent::{
    ExternalTurnReq, ExternalTurnRes, LoopPhase, PreTurnPayload, ResumeReq,
};
use nacho_contracts::{services, topics};
use serde_json::Value;
use tokio::sync::Notify;

use super::{FakeHost, block_on, event_kinds, model_config, request, requests};
use crate::host::{Host, HostError, HostFuture, decode, encode};
use crate::{api, driver, store};

const EXT_SERVICE: &str = "service.external_loop";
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
    host.resume_replies
        .lock()
        .unwrap()
        .push(Ok(ExternalTurnRes {
            stop: None,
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
    host.timers.lock().unwrap().clear();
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
    super::assert_turn_events(&host.inner.fake, first.turn_id);
}

#[test]
fn stopped_external_turn_keeps_partial_message_without_recovery() {
    for reason in [
        "max_tokens",
        "cancelled",
        "failed",
        "refusal",
        "max_turn_requests",
    ] {
        let host = RecoveryHost::default();
        let stop = nacho_contracts::agent::TurnStop {
            reason: reason.into(),
            message: "partial stop".into(),
            retryable: true,
        };
        *host.inner.ext_reply.lock().unwrap() = Some(Ok(ExternalTurnRes {
            stop: Some(stop),
            answer: "partial".into(),
            prompt_tokens: Some(12),
            context_window: Some(500),
        }));
        let res = block_on(driver::run_turn(&host, recovery_request(reason))).unwrap();
        assert_eq!(res.stop.unwrap().reason, reason);
        let saved = recovery_checkpoint(&host, reason);
        assert_eq!(saved.stop.unwrap().reason, reason);
        assert_eq!(saved.messages.last().unwrap().content, "partial");
        assert_eq!(saved.prompt_usage.unwrap().prompt_tokens, 12);
        assert!(host.timers.lock().unwrap().is_empty());
        let events = event_kinds(&host.inner.fake);
        assert_eq!(
            events.iter().filter(|k| *k == "assistant_message").count(),
            1
        );
        if reason == "cancelled" {
            assert!(events.iter().any(|k| k == "cancelled"));
        } else {
            assert!(matches!(res.phase, LoopPhase::Failed { .. }));
            assert!(events.iter().any(|k| k == "error"));
        }
    }
}

#[test]
fn cancellation_while_running_preserves_the_drained_partial_once() {
    let host = RecoveryHost::default();
    host.inner.hold_external.store(true, Ordering::Relaxed);
    *host.inner.ext_reply.lock().unwrap() = Some(Ok(ExternalTurnRes {
        stop: Some(nacho_contracts::agent::TurnStop {
            reason: "cancelled".into(),
            message: "Stopped.".into(),
            retryable: false,
        }),
        answer: "partial while stopping".into(),
        ..ExternalTurnRes::default()
    }));
    let turn = driver::run_turn(&host, recovery_request("live"));
    let mut turn = std::pin::pin!(turn);
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(std::future::Future::poll(turn.as_mut(), &mut cx).is_pending());
    assert_eq!(host.inner.paused.load(Ordering::Relaxed), 1);
    block_on(driver::request_cancel(&host, "live")).unwrap();
    host.inner.release.notify_one();
    let response = block_on(turn).unwrap();
    assert_eq!(response.stop.unwrap().reason, "cancelled");
    let saved = recovery_checkpoint(&host, "live");
    assert_eq!(
        saved.messages.last().unwrap().content,
        "partial while stopping"
    );
    let kinds = event_kinds(&host.inner.fake);
    for name in ["assistant_message", "cancelled"] {
        assert_eq!(kinds.iter().filter(|&k| k == name).count(), 1);
    }
    assert!(host.timers.lock().unwrap().is_empty());
}

fn pause_external(host: &RecoveryHost) {
    super::pause::request_pause(&host.inner.fake);
    *host.inner.ext_reply.lock().unwrap() = Some(Ok(ExternalTurnRes {
        stop: Some(nacho_contracts::agent::TurnStop {
            reason: "paused_for_update".into(),
            message: "Paused for runtime update".into(),
            retryable: true,
        }),
        ..Default::default()
    }));
    let first = block_on(driver::run_turn(host, request(5, None))).unwrap();
    assert_eq!(
        first.phase,
        LoopPhase::PendingExternal {
            service: EXT_SERVICE.into()
        }
    );
    assert_eq!(recovery_checkpoint(host, "session").phase, first.phase);
    super::pause::check_pause(&host.inner.fake, true);
}

#[test]
fn external_update_pause_preserves_inputs() {
    let host = RecoveryHost::default();
    super::pause::seed_inputs(&host.inner.fake);
    pause_external(&host);
    super::pause::check_inputs(&host.inner.fake);
}

#[test]
fn external_update_pause_preserves_checkpoint_and_resumes_without_user_input() {
    let host = RecoveryHost::default();
    pause_external(&host);
    host.resume_replies
        .lock()
        .unwrap()
        .push(Ok(ExternalTurnRes {
            answer: "done".into(),
            ..Default::default()
        }));
    assert!(matches!(
        super::pause::resume(&host).phase,
        LoopPhase::Completed { .. }
    ));
    assert!(!block_on(store::is_pause_requested(&host, "session")).unwrap());
    let requests = host.resume_requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].prompt,
        "Your turn was briefly paused for a runtime update. All completed tool calls and workspace changes were preserved. Continue directly from where you left off without repeating completed work."
    );
    assert_eq!(
        event_kinds(&host.inner.fake)
            .iter()
            .filter(|k| *k == "user_message")
            .count(),
        1
    );
}
