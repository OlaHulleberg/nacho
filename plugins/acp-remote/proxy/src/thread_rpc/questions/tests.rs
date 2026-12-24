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
        .request(&sample(), &mut StreamCollector::default())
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
    let mut collector = StreamCollector::default();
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
            .request(&secret, &mut StreamCollector::default())
            .is_none()
    );
    assert!(rx.try_recv().is_err());
    let reply = super::super::build_approval_reply(
        &json!(12),
        "item/tool/requestUserInput",
        nacho_contracts::llm::PermissionMode::FullAccess,
        false,
    );
    assert!(reply.get("result").is_none());
    assert_eq!(reply["error"]["code"], -32601);
}
