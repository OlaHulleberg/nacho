use nacho_contracts::agent::PromptUsage;
use nacho_contracts::llm::ChatMessage;

use super::*;

const WINDOW: u32 = 60_000;

fn big(role: &str, label: &str) -> ChatMessage {
    json_message(role, &format!("{label}{}", "x".repeat(20_000)))
}

fn conversation() -> Vec<ChatMessage> {
    let mut messages = vec![json_message("system", "old head")];
    for index in 0..10 {
        let role = if index % 2 == 0 { "user" } else { "assistant" };
        messages.push(big(role, &format!("m{index}-")));
    }
    messages
}

fn seeded(host: &FakeHost, usage: Option<PromptUsage>) {
    let mut state = checkpoint(4);
    state.messages = conversation();
    state.prompt_usage = usage;
    *host
        .checkpoint
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Some(state);
}

fn queue(host: &FakeHost, completions: Vec<CompleteRes>) {
    host.completions
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .extend(completions);
}

fn windowed(window: Option<u32>) -> RunTurnReq {
    let mut req = request(4, None);
    req.context_window = window;
    req
}

#[allow(clippy::unwrap_used)]
fn stored(host: &FakeHost) -> LoopCheckpoint {
    host.checkpoint
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
        .unwrap()
}

fn request_count(host: &FakeHost) -> usize {
    host.requests
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .len()
}

fn sent_messages(host: &FakeHost, index: usize) -> Vec<ChatMessage> {
    host.requests
        .lock()
        .unwrap_or_else(|error| error.into_inner())[index]
        .messages
        .clone()
}

#[test]
fn a_failing_summary_lets_the_step_run_on_the_untouched_messages() {
    let host = FakeHost::default();
    seeded(&host, None);
    let mut previous = stored(&host);
    previous.drop_on_compaction_indices = vec![9];
    block_on(store::save(&host, &previous)).unwrap();
    host.complete_errors
        .lock()
        .unwrap()
        .push_back(HostError::new("provider", "boom"));
    queue(&host, vec![response("final", Vec::new())]);
    let turn = block_on(driver::run_turn(&host, windowed(Some(WINDOW)))).unwrap();
    assert_eq!(
        turn.phase,
        LoopPhase::Completed {
            answer: "final".to_owned()
        }
    );
    assert_eq!(request_count(&host), 2);
    let sent = sent_messages(&host, 1);
    assert_eq!(sent.len(), 12);
    assert!(sent[9].content.starts_with("m8-"));
    let after = stored(&host);
    assert_eq!(after.messages.len(), 13);
    assert_eq!(after.drop_on_compaction_indices, [9]);
}
