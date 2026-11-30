use super::*;

use nacho_contracts::agent::PreModelMessage;

fn append_hook(visible: bool) -> InterceptFn {
    Box::new(move |_, mut payload| {
        if payload.phase == PreModelPhase::BeforeStep {
            payload.append.push(PreModelMessage {
                content: "from hook".to_owned(),
                images: Vec::new(),
                visible,
            });
        }
        payload
    })
}

#[test]
fn without_hook_or_steer_nothing_is_added() {
    let host = FakeHost::default();
    queue_completions(&host, &["done"]);
    block_on(driver::run_turn(&host, request(4, None))).unwrap();
    assert_eq!(request_texts(&host, 0), ["hello"]);
    assert_eq!(
        seen_phases(&host),
        [PreModelPhase::BeforeStep, PreModelPhase::BeforeFinish]
    );
}

#[test]
fn hook_messages_come_before_steers() {
    let mut host = FakeHost::default();
    queue_completions(&host, &["done"]);
    host.interceptor = Some(append_hook(false));
    steer_text(&host, "user says").unwrap();
    block_on(driver::run_turn(&host, request(4, None))).unwrap();
    assert_eq!(request_texts(&host, 0), ["hello", "from hook", "user says"]);
}

#[test]
fn hidden_messages_log_as_context_and_visible_as_user() {
    let mut host = FakeHost::default();
    queue_completions(&host, &["done"]);
    host.interceptor = Some(append_hook(false));
    block_on(driver::run_turn(&host, request(4, None))).unwrap();
    assert!(event_kinds(&host).contains(&"context_message".to_owned()));

    let mut host = FakeHost::default();
    queue_completions(&host, &["done"]);
    host.interceptor = Some(append_hook(true));
    block_on(driver::run_turn(&host, request(4, None))).unwrap();
    let kinds = event_kinds(&host);
    assert!(!kinds.contains(&"context_message".to_owned()));
    assert_eq!(kinds.iter().filter(|k| *k == "user_message").count(), 2);
}

#[test]
fn hook_error_adds_no_external_messages_but_steers_still_land() {
    let host = FakeHost {
        fail_intercept: true,
        ..FakeHost::default()
    };
    queue_completions(&host, &["done"]);
    steer_text(&host, "still here").unwrap();
    let turn = block_on(driver::run_turn(&host, request(4, None))).unwrap();
    assert!(matches!(turn.phase, LoopPhase::Completed { .. }));
    assert_eq!(request_texts(&host, 0), ["hello", "still here"]);
}

#[test]
fn cancelled_turn_does_not_drain_at_finish() {
    let mut host = FakeHost::default();
    queue_completions(&host, &["done"]);
    host.interceptor = Some(Box::new(|host, payload| {
        let _ = block_on(store::cancel(host, "session"));
        payload
    }));
    block_on(driver::run_turn(&host, request(4, None))).unwrap();
    assert_eq!(seen_phases(&host), [PreModelPhase::BeforeStep]);
}

#[test]
fn no_finish_drain_when_max_steps_is_reached() {
    let host = FakeHost::default();
    queue_completions(&host, &["done"]);
    block_on(driver::run_turn(&host, request(1, None))).unwrap();
    assert_eq!(seen_phases(&host), [PreModelPhase::BeforeStep]);
}
