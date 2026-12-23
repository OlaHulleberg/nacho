#![allow(clippy::unwrap_used, clippy::expect_used)]

use nacho_contracts::agent::{LoopPhase, ResumeReq};
use nacho_contracts::llm::ChatMessage;
use super::{FakeHost, block_on, checkpoint, response, tool_call};
use crate::driver;
use crate::machine;
use crate::store;

pub(super) fn assert_paired(messages: &[ChatMessage]) {
    for (index, message) in messages.iter().enumerate() {
        if message.role != "assistant" || message.tool_calls.is_empty() {
            continue;
        }
        let following = &messages[index + 1..];
        for call in &message.tool_calls {
            assert!(
                following
                    .iter()
                    .take(message.tool_calls.len())
                    .any(|next| next.role == "tool"
                        && next.tool_call_id.as_deref() == Some(call.id.as_str())),
                "tool call {} has no result right after it",
                call.id
            );
        }
    }
}

#[test]
fn stop_during_a_tool_call_leaves_no_unpaired_call() {
    let host = FakeHost::default();
    let mut state = checkpoint(8);
    machine::accept_model(
        &mut state,
        response("", vec![tool_call("c1", r#"{"code": "x"}"#)]),
    );
    *host.checkpoint.lock().unwrap() = Some(state);
    block_on(store::cancel(&host, "session")).expect("cancel");
    let turn = block_on(driver::resume(
        &host,
        ResumeReq {
            session_id: "session".to_owned(),
            step_budget: None,
        },
    ))
    .expect("resume");
    assert!(matches!(turn.phase, LoopPhase::Completed { .. }));
    let saved = host.checkpoint.lock().unwrap().clone().expect("checkpoint");
    assert_paired(&saved.messages);
}
