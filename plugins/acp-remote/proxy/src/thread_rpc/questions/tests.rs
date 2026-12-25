#![allow(clippy::unwrap_used)]

use super::*;

fn sample() -> Value {
    json!({
        "id":12,
        "params":{"autoResolutionMs":50,"questions":[{"id":"x","question":"When?"}]}
    })
}

#[tokio::test(start_paused = true)]
async fn deadline_clears_request_without_selecting_an_option() {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let questions = Questions::new(1, Some(PendingQuestions::default()), tx);
    questions
        .request(&sample(), &mut CodexEvents::default())
        .unwrap();
    let id = expired(questions.next_timeout()).await;
    let reply = questions.answer(&id, BTreeMap::new()).unwrap();
    assert_eq!(reply["id"], 12);
    assert_eq!(reply["result"], json!({"answers":{}}));
    assert!(questions.next_timeout().is_none());
    assert_eq!(rx.try_recv().unwrap()["id"], id);
    assert_eq!(rx.try_recv().unwrap()["type"], "status");
    assert_eq!(rx.try_recv().unwrap()["type"], "question_closed");
}

#[test]
fn resolution_and_turn_end_revoke_only_live_requests() {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let pending = PendingQuestions::default();
    let questions = Questions::new(1, Some(pending.clone()), tx);
    let mut collector = CodexEvents::default();
    questions.request(&sample(), &mut collector).unwrap();
    let mut second = sample();
    second["id"] = json!(13);
    questions.request(&second, &mut collector).unwrap();
    questions.resolved(&json!(12));
    assert_eq!(pending.lock().len(), 1);
    drop(questions);
    assert!(pending.lock().is_empty());
    let mut closes = 0;
    while let Ok(event) = rx.try_recv() {
        closes += usize::from(event["type"] == "question_closed");
    }
    assert_eq!(closes, 2);
}

#[test]
fn no_implicit_approval_or_secret_capture() {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let questions = Questions::new(1, Some(PendingQuestions::default()), tx);
    let mut secret = sample();
    secret["params"]["questions"][0]["isSecret"] = json!(true);
    assert!(
        questions
            .request(&secret, &mut CodexEvents::default())
            .is_none()
    );
    assert!(rx.try_recv().is_err());
    secret["method"] = json!("item/tool/requestUserInput");
    let reply = super::super::server_reply(
        &secret,
        nacho_contracts::llm::PermissionMode::FullAccess,
        false,
    );
    assert_eq!(reply["result"], json!({"answers":{}}));
}

#[test]
fn repeated_message_completion_does_not_reopen_a_followup() {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut questions = Questions::new(1, Some(PendingQuestions::default()), tx);
    let mut item = json!({"id":"message-a","questions":sample()["params"]["questions"]});
    questions.message(&item);
    let first = rx.try_recv().unwrap();
    assert_eq!(first["type"], "question");
    questions.received(first["id"].as_str().unwrap());
    questions.message(&item);
    item["id"] = json!("message-b");
    questions.message(&item);
    let mut count = 0;
    while let Ok(event) = rx.try_recv() {
        count += usize::from(event["type"] == "question");
    }
    assert_eq!(count, 1);
}

#[test]
fn explicit_dismissal_replies_once_and_does_not_accept_a_partial_choice() {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let pending = PendingQuestions::default();
    let questions = Questions::new(1, Some(pending.clone()), tx);
    let mut request = sample();
    request["params"]["questions"] = json!([{"id":"a","question":"A?"},{"id":"b","question":"B?"}]);
    request["params"]["autoResolutionMs"] = json!(30000);
    questions
        .request(&request, &mut CodexEvents::default())
        .unwrap();
    let event = rx.try_recv().unwrap();
    let id = event["id"].as_str().unwrap();
    assert!(!pending.accepts(id, &[("q0".into(), "A".into())].into()));
    assert!(pending.accepts(id, &BTreeMap::new()));
    let reply = questions.answer(id, BTreeMap::new()).unwrap();
    assert_eq!(
        reply,
        json!({"jsonrpc":"2.0","id":12,"result":{"answers":{}}})
    );
    assert!(!pending.accepts(id, &BTreeMap::new()));
    assert!(questions.answer(id, BTreeMap::new()).is_none());
}
