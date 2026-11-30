use super::*;

fn steer_at(step: u32, text: &'static str) -> InterceptFn {
    Box::new(move |host, payload| {
        if payload.step == step && payload.phase == PreModelPhase::BeforeStep {
            let _ = steer_text(host, text);
        }
        payload
    })
}

#[allow(clippy::unwrap_used)]
fn stored_checkpoint(host: &FakeHost) -> LoopCheckpoint {
    host.checkpoint
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
        .unwrap()
}

#[test]
fn steer_rejects_empty_input() {
    let host = FakeHost::default();
    assert!(steer_text(&host, "  ").is_err());
    let request = SteerReq {
        session_id: " ".to_owned(),
        prompt: "go".to_owned(),
        images: Vec::new(),
    };
    assert!(block_on(steer::enqueue(&host, request)).is_err());
}

#[test]
fn steer_before_turn_lands_after_the_prompt() {
    let host = FakeHost::default();
    queue_completions(&host, &["done"]);
    steer_text(&host, "change course").unwrap();
    let turn = block_on(driver::run_turn(&host, request(4, None))).unwrap();
    assert!(matches!(turn.phase, LoopPhase::Completed { .. }));
    assert_eq!(request_texts(&host, 0), ["hello", "change course"]);
    assert_eq!(stored_checkpoint(&host).steer_seq, 1);
    let kinds = event_kinds(&host);
    assert_eq!(kinds.iter().filter(|k| *k == "user_message").count(), 2);
}

#[test]
fn steer_mid_turn_is_last_message_of_next_model_call() {
    let mut host = scripted_host();
    host.interceptor = Some(steer_at(2, "mid-turn"));
    block_on(driver::run_turn(&host, request(6, None))).unwrap();
    let texts = request_texts(&host, 1);
    assert_eq!(texts.last().map(String::as_str), Some("mid-turn"));
    assert!(!request_texts(&host, 0).contains(&"mid-turn".to_owned()));
}

#[test]
fn steers_are_drained_once_before_finish_and_turn_continues() {
    let mut host = FakeHost::default();
    queue_completions(&host, &["first", "second"]);
    host.interceptor = Some(Box::new(|host, payload| {
        if payload.phase == PreModelPhase::BeforeFinish && payload.step == 1 {
            let _ = steer_text(host, "one more thing");
        }
        payload
    }));
    let turn = block_on(driver::run_turn(&host, request(6, None))).unwrap();
    assert_eq!(
        turn.phase,
        LoopPhase::Completed {
            answer: "second".to_owned()
        }
    );
    assert_eq!(
        request_texts(&host, 1).last().map(String::as_str),
        Some("one more thing")
    );
    let done = emitted_topics(&host)
        .iter()
        .filter(|topic| *topic == topics::AGENT_DONE)
        .count();
    assert_eq!(done, 1);
}

#[test]
fn two_steers_keep_their_order() {
    let host = FakeHost::default();
    queue_completions(&host, &["done"]);
    steer_text(&host, "first").unwrap();
    steer_text(&host, "second").unwrap();
    block_on(driver::run_turn(&host, request(4, None))).unwrap();
    assert_eq!(request_texts(&host, 0), ["hello", "first", "second"]);
}

#[test]
fn cursor_survives_a_checkpoint_reload() {
    let host = FakeHost::default();
    queue_completions(&host, &["a", "b"]);
    steer_text(&host, "once").unwrap();
    block_on(driver::run_turn(&host, request(4, None))).unwrap();
    block_on(driver::run_turn(&host, request(4, None))).unwrap();
    let second = request_texts(&host, 1);
    assert_eq!(second.iter().filter(|text| *text == "once").count(), 1);
    assert_eq!(stored_checkpoint(&host).steer_seq, 1);
}

#[test]
fn continued_turn_logs_its_answer_but_no_empty_answer_error() {
    let mut host = FakeHost::default();
    queue_completions(&host, &["first", "second"]);
    host.interceptor = Some(Box::new(|host, payload| {
        if payload.phase == PreModelPhase::BeforeFinish && payload.step == 1 {
            let _ = steer_text(host, "one more thing");
        }
        payload
    }));
    block_on(driver::run_turn(&host, request(6, None))).unwrap();
    let kinds = event_kinds(&host);
    assert!(!kinds.contains(&"error".to_owned()));
    assert_eq!(kinds.iter().filter(|k| *k == "assistant_message").count(), 2);
    let chat: Vec<&str> = kinds
        .iter()
        .map(String::as_str)
        .filter(|kind| kind.ends_with("_message"))
        .collect();
    assert_eq!(
        chat,
        ["user_message", "assistant_message", "user_message", "assistant_message"]
    );
}

#[test]
fn finished_turn_without_steer_still_logs_the_answer_and_the_empty_answer_error() {
    let host = FakeHost::default();
    queue_completions(&host, &["done"]);
    block_on(driver::run_turn(&host, request(4, None))).unwrap();
    assert!(event_kinds(&host).contains(&"assistant_message".to_owned()));

    let host = FakeHost::default();
    queue_completions(&host, &[""]);
    block_on(driver::run_turn(&host, request(4, None))).unwrap();
    assert!(event_kinds(&host).contains(&"error".to_owned()));
}

#[test]
fn resumed_step_after_the_drain_save_does_not_deliver_again() {
    let mut host = FakeHost::default();
    queue_completions(&host, &["first", "second"]);
    host.interceptor = Some(Box::new(|_, mut payload| {
        if payload.phase == PreModelPhase::BeforeStep {
            payload.append.push(nacho_contracts::agent::PreModelMessage {
                content: "ctx".to_owned(),
                images: Vec::new(),
                visible: false,
            });
        }
        payload
    }));
    block_on(driver::run_turn(&host, request(4, None))).unwrap();
    let mut crashed = stored_checkpoint(&host);
    assert_eq!(crashed.drained_step, Some(0));
    crashed.phase = LoopPhase::PendingModel;
    crashed.step = 0;
    crashed.messages.retain(|msg| msg.role != "assistant");
    *host
        .checkpoint
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Some(crashed);
    let before = seen_phases(&host).len();
    let resume = ResumeReq {
        session_id: "session".to_owned(),
        step_budget: None,
    };
    block_on(driver::resume(&host, resume)).unwrap();
    let last = host.requests.lock().unwrap_or_else(|error| error.into_inner()).len() - 1;
    let ctx = request_texts(&host, last).iter().filter(|text| *text == "ctx").count();
    assert_eq!(ctx, 1);
    let step_calls = seen_phases(&host)[before..]
        .iter()
        .filter(|phase| **phase == PreModelPhase::BeforeStep)
        .count();
    assert_eq!(step_calls, 0);
}
