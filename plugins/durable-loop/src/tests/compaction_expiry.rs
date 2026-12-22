use super::compact_tests::{compact_request, queue_completions, stored_checkpoint};
use super::*;
use crate::compact;

fn input(content: &str, visible: bool) -> PreModelMessage {
    PreModelMessage {
        automation: None,
        content: content.to_owned(),
        audio: Vec::new(),
        images: Vec::new(),
        attachments: Vec::new(),
        visible,
        expire_on_compact: true,
        continuation: Default::default(),
    }
}

fn run_with_inputs(
    host: &FakeHost,
    prompt: &str,
    inputs: Vec<PreModelMessage>,
) -> Result<(), HostError> {
    host.pre_model_inject
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .push_back(inputs);
    queue_completions(host, &["done"]);
    let mut req = request(4, None);
    req.prompt = prompt.to_owned();
    let turn = block_on(driver::run_turn(host, req))?;
    assert!(matches!(turn.phase, LoopPhase::Completed { .. }));
    Ok(())
}

#[test]
fn manual_compaction_expires_only_marked_hidden_inputs_in_summary_retry_and_tail() {
    let host = FakeHost::default();
    let repeated = "same input";
    run_with_inputs(
        &host,
        "early prompt",
        vec![
            input("ordinary visible input", true),
            input("older marked input", false),
        ],
    )
    .unwrap();
    run_with_inputs(&host, &"x".repeat(68_000), vec![]).unwrap();
    let ordinary_hidden: PreModelMessage =
        decode(json!({"content": repeated, "visible": false})).unwrap();
    assert!(!ordinary_hidden.expire_on_compact);
    assert!(
        encode(&ordinary_hidden)
            .unwrap()
            .get("expire_on_compact")
            .is_none()
    );
    run_with_inputs(
        &host,
        repeated,
        vec![
            ordinary_hidden,
            input("visible tail", true),
            input(repeated, false),
        ],
    )
    .unwrap();
    let before = stored_checkpoint(&host);
    assert_eq!(before.drop_on_compaction_indices, [3, 10]);
    let events_before = host.events.lock().unwrap().clone();
    host.complete_errors
        .lock()
        .unwrap()
        .push_back(HostError::new("provider", "context length exceeded"));
    queue_completions(&host, &["summary"]);

    let result = block_on(compact::compact(&host, compact_request())).unwrap();
    assert!(result.compacted);

    let calls = requests(&host);
    assert_eq!(calls.len(), 5);
    let first_transcript = &calls[3].messages[1].content;
    assert!(first_transcript.contains("ordinary visible input"));
    for call in &calls[3..] {
        assert!(!call.messages[1].content.contains("older marked input"));
    }
    let after = stored_checkpoint(&host);
    assert!(after.drop_on_compaction_indices.is_empty());
    let tail: Vec<_> = after.messages[after.messages.len() - 4..]
        .iter()
        .map(|message| message.content.as_str())
        .collect();
    assert_eq!(tail, [repeated, repeated, "visible tail", "done"]);
    assert_eq!(
        host.events.lock().unwrap()[..events_before.len()],
        events_before
    );
}
