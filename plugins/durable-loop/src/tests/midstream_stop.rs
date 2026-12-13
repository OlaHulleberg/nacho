#![allow(clippy::unwrap_used, clippy::expect_used)]

use nacho_contracts::agent::{LoopPhase, TurnRes};
use nacho_contracts::llm::CompleteRes;
use nacho_contracts::topics;
use serde_json::{Value, json};

use super::{FakeHost, block_on, emitted_topics, request, response, tool_call};
use crate::driver;

fn run(cancel: bool) -> (FakeHost, TurnRes) {
    run_with(cancel, response("partial text", Vec::new()))
}

fn run_with(cancel: bool, reply: CompleteRes) -> (FakeHost, TurnRes) {
    let host = FakeHost::default();
    *host.cancel_in_complete.lock().unwrap() = cancel;
    host.completions.lock().unwrap().push_back(reply);
    let turn = block_on(driver::run_turn(&host, request(4, None))).expect("turn ends");
    (host, turn)
}

fn events_of(host: &FakeHost, kind: &str) -> Vec<Value> {
    host.events
        .lock()
        .unwrap()
        .iter()
        .filter(|(seen, _)| seen == kind)
        .map(|(_, payload)| payload.clone())
        .collect()
}

fn count(host: &FakeHost, topic: &str) -> usize {
    emitted_topics(host)
        .iter()
        .filter(|seen| *seen == topic)
        .count()
}

#[test]
fn a_cancel_during_the_model_call_ends_the_turn_stopped() {
    let (host, turn) = run(true);
    assert_eq!(
        turn.phase,
        LoopPhase::Completed {
            answer: "Stopped.".to_owned()
        }
    );
    let cancelled = events_of(&host, "cancelled");
    assert_eq!(cancelled.len(), 1);
    assert_eq!(cancelled[0]["turn_id"], json!(turn.turn_id));
    let assistant = events_of(&host, "assistant_message");
    assert_eq!(assistant.len(), 1);
    assert_eq!(assistant[0]["content"], "partial text");
    assert!(events_of(&host, "error").is_empty());
    assert_eq!(count(&host, topics::AGENT_DONE), 1);
    assert_eq!(count(&host, topics::AGENT_CANCELLED), 1);
}

#[test]
fn a_reply_without_a_cancel_completes_with_its_answer() {
    let (host, turn) = run(false);
    assert_eq!(
        turn.phase,
        LoopPhase::Completed {
            answer: "partial text".to_owned()
        }
    );
    assert!(events_of(&host, "cancelled").is_empty());
    assert_eq!(events_of(&host, "assistant_message").len(), 1);
    assert_eq!(count(&host, topics::AGENT_DONE), 1);
    assert_eq!(count(&host, topics::AGENT_CANCELLED), 0);
}

#[test]
fn a_cancel_during_a_tool_calling_reply_stops_before_the_tool_runs() {
    let reply = response(
        "partial text",
        vec![tool_call("call-1", r#"{"code": "x"}"#)],
    );
    let (host, turn) = run_with(true, reply);
    assert_eq!(
        turn.phase,
        LoopPhase::Completed {
            answer: "Stopped.".to_owned()
        }
    );
    assert_eq!(events_of(&host, "assistant_message").len(), 1);
    assert!(events_of(&host, "tool_call").is_empty());
    let saved = host
        .checkpoint
        .lock()
        .unwrap()
        .clone()
        .expect("checkpoint saved");
    let last = saved.messages.last().expect("messages");
    assert_eq!(last.role, "tool");
    assert_eq!(last.tool_call_id.as_deref(), Some("call-1"));
    assert_eq!(last.content, "no result: turn stopped");
    assert_eq!(
        saved.messages[saved.messages.len() - 2].content,
        "partial text"
    );
    assert_eq!(events_of(&host, "cancelled").len(), 1);
    assert_eq!(count(&host, topics::AGENT_DONE), 1);
}

fn transport_failure(cancel: bool) -> (FakeHost, TurnRes) {
    let host = FakeHost::default();
    *host.cancel_in_complete.lock().unwrap() = cancel;
    host.complete_errors
        .lock()
        .unwrap()
        .push_back(crate::host::HostError::new(
            "transport",
            "EOF while parsing a value",
        ));
    let turn = block_on(driver::run_turn(&host, request(4, None))).unwrap();
    (host, turn)
}

#[test]
fn stop_before_first_chunk_wins_over_a_late_transport_failure() {
    let (host, turn) = transport_failure(true);
    assert_eq!(
        turn.phase,
        LoopPhase::Completed {
            answer: "Stopped.".into()
        }
    );
    assert_eq!(events_of(&host, "cancelled").len(), 1);
    assert!(events_of(&host, "error").is_empty());
    assert!(events_of(&host, "assistant_message").is_empty());
    assert_eq!(count(&host, topics::AGENT_DONE), 1);
    assert_eq!(count(&host, topics::AGENT_CANCELLED), 1);
    assert!(!block_on(crate::store::is_cancelled(&host, "session")));
}

#[test]
fn the_same_transport_failure_without_stop_remains_a_failure() {
    let (host, turn) = transport_failure(false);
    assert!(matches!(turn.phase, LoopPhase::Failed { .. }));
    assert!(events_of(&host, "cancelled").is_empty());
    assert_eq!(events_of(&host, "error").len(), 1);
    assert_eq!(count(&host, topics::AGENT_CANCELLED), 0);
    assert_eq!(count(&host, topics::AGENT_DONE), 1);
}

#[test]
fn running_loop_offers_a_session_bound_stop_that_expires_when_idle() {
    use crate::{api, store};
    use nacho_contracts::services;
    let host = FakeHost::default();
    block_on(store::start_turn(&host, "session"));
    let status = block_on(api::dispatch(
        &host,
        services::LOOP,
        "turn_status",
        json!({"session_id": "session"}),
    ))
    .unwrap();
    let action = status["cancel_action"].clone();
    assert_eq!(action["payload"]["session_id"], "session");
    let click = || {
        block_on(api::dispatch(
            &host,
            services::LOOP,
            "ui_action",
            action.clone(),
        ))
        .unwrap()
    };
    assert_eq!(click()["ok"], true);
    assert!(block_on(store::is_cancelled(&host, "session")));
    block_on(store::finish_turn(&host, "session"));
    click();
    assert!(!block_on(store::is_cancelled(&host, "session")));
}
