#![allow(clippy::unwrap_used)]

use super::compact_tests::{queue_completions, stored_checkpoint};
use super::*;

fn inject_context(payload: &mut PreModelPayload) {
    if payload.step < 2 {
        payload.messages.push(
            decode(json!({
                "content": format!("context {}", payload.step),
                "visible": false
            }))
            .unwrap(),
        );
    }
}

fn interrupt_completion(host: &FakeHost) {
    host.block_completion.store(true, Ordering::Relaxed);
    {
        let mut turn = std::pin::pin!(driver::run_turn(host, request(4, None)));
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        while host.block_completion.load(Ordering::Relaxed) {
            assert!(turn.as_mut().poll(&mut cx).is_pending());
        }
    }
    assert!(matches!(
        stored_checkpoint(host).phase,
        LoopPhase::PendingModel
    ));
}

fn resume(host: &FakeHost) {
    let result = block_on(driver::resume(
        host,
        ResumeReq {
            session_id: "session".into(),
            step_budget: None,
        },
    ))
    .unwrap();
    assert!(matches!(result.phase, LoopPhase::Completed { .. }));
}

fn assert_context_once(host: &FakeHost, index: usize, content: &str) {
    let sent = requests(host);
    assert_eq!(
        sent[index]
            .messages
            .iter()
            .filter(|m| m.content == content)
            .count(),
        1
    );
    let events = host.events.lock().unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|(kind, data)| kind == "context_message" && data["content"] == content)
            .count(),
        1
    );
}

#[test]
fn interrupted_completion_reuses_context_and_runs_hook_on_next_step() {
    let host = FakeHost {
        pre_model_hook: Some(inject_context),
        ..Default::default()
    };
    interrupt_completion(&host);
    queue_completions(&host, &["first", "second"]);
    resume(&host);
    assert_context_once(&host, 0, "context 0");
    assert_context_once(&host, 1, "context 1");
}

#[test]
fn budget_pause_reuses_on_done_continuation() {
    let host = FakeHost {
        pre_model_hook: Some(inject_context),
        ..Default::default()
    };
    queue_completions(&host, &["first", "second"]);
    let paused = block_on(driver::run_turn(&host, request(4, Some(1)))).unwrap();
    assert!(matches!(paused.phase, LoopPhase::PendingModel));
    resume(&host);
    assert_context_once(&host, 1, "context 1");
}

#[test]
fn interrupted_empty_hook_allows_new_steer_on_resume() {
    let host = FakeHost::default();
    interrupt_completion(&host);
    let steer = decode(json!({"session_id":"session", "content":"new steer"})).unwrap();
    block_on(store::enqueue_steer(&host, &steer)).unwrap();
    queue_completions(&host, &["done"]);
    resume(&host);
    assert!(
        requests(&host)[0]
            .messages
            .iter()
            .any(|m| m.content == "new steer")
    );
}
