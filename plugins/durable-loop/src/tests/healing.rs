#![allow(clippy::unwrap_used, clippy::expect_used)]

use nacho_contracts::llm::ChatMessage;
use serde_json::json;

use super::pairing::assert_paired;
use super::{checkpoint, named_call, request};
use crate::machine;

fn message(role: &str, content: &str) -> ChatMessage {
    super::json_message(role, content)
}

fn assistant_with_calls() -> ChatMessage {
    ChatMessage {
        tool_calls: vec![
            named_call("c1", "read_file", json!({"path": "a"})),
            named_call("c2", "read_file", json!({"path": "b"})),
        ],
        ..message("assistant", "")
    }
}

fn tool_result(call_id: &str) -> ChatMessage {
    ChatMessage {
        tool_call_id: Some(call_id.to_owned()),
        ..message("tool", "{}")
    }
}

#[test]
fn a_new_turn_answers_the_calls_an_interrupted_turn_left_open() {
    let mut previous = checkpoint(8);
    previous.messages = vec![
        message("user", "first"),
        assistant_with_calls(),
        tool_result("c1"),
    ];
    let started = machine::new_turn(Some(previous), &request(8, None));
    assert_paired(&started.messages);
    let roles: Vec<&str> = started
        .messages
        .iter()
        .map(|item| item.role.as_str())
        .collect();
    assert_eq!(roles, ["user", "assistant", "tool", "tool", "user"]);
    assert_eq!(
        started.messages[3].content,
        "no result: previous turn was interrupted"
    );
}

#[test]
fn a_new_turn_after_a_clean_history_adds_no_results() {
    let mut previous = checkpoint(8);
    previous.messages = vec![
        message("user", "first"),
        assistant_with_calls(),
        tool_result("c1"),
        tool_result("c2"),
        message("assistant", "done"),
    ];
    let started = machine::new_turn(Some(previous), &request(8, None));
    assert_eq!(started.messages.len(), 6);
}

#[test]
fn ending_a_turn_never_answers_calls_behind_a_later_message() {
    let mut state = checkpoint(8);
    state.messages = vec![
        message("user", "first"),
        assistant_with_calls(),
        message("user", "later"),
        message("assistant", "text only"),
    ];
    let before = state.messages.len();
    machine::set_failed(&mut state, "boom");
    machine::set_completed(&mut state, "done");
    assert_eq!(state.messages.len(), before);
}

#[test]
fn a_partially_answered_tail_answers_only_the_open_call() {
    let mut state = checkpoint(8);
    state.messages = vec![
        message("user", "first"),
        assistant_with_calls(),
        tool_result("c1"),
    ];
    machine::set_failed(&mut state, "boom");
    assert_paired(&state.messages);
    assert_eq!(state.messages.len(), 4);
    assert_eq!(state.messages[3].tool_call_id.as_deref(), Some("c2"));
}
