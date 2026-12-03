use nacho_contracts::agent::{LoopPhase, ResumeReq};
use nacho_contracts::topics;

use super::{
    FakeHost, block_on, emitted_topics, event_kinds, model_config, request, requests, response,
};
use crate::driver;
use crate::host::HostError;

#[test]
fn pre_turn_model_override_is_used_after_resume() {
    let host = FakeHost::default();
    let mut selected = model_config();
    selected.model = "selected-model".to_owned();
    selected.account_id = Some("selected-account".to_owned());
    *host.pre_turn_override.lock().unwrap() = Some((selected, None));
    let parked = block_on(driver::run_turn(&host, request(4, Some(0)))).unwrap();
    assert_eq!(parked.phase, LoopPhase::PendingModel);
    assert!(requests(&host).is_empty());

    host.complete_errors
        .lock()
        .unwrap()
        .push_back(HostError::new("http_429", "rate limited"));
    let resumed = block_on(driver::resume(
        &host,
        ResumeReq {
            session_id: parked.session_id,
            step_budget: None,
        },
    ))
    .unwrap();
    assert!(matches!(resumed.phase, LoopPhase::Failed { .. }));
    let reqs = requests(&host);
    assert_eq!(reqs[0].config.model, "selected-model");
    assert_eq!(
        reqs[0].config.account_id.as_deref(),
        Some("selected-account")
    );
    assert_eq!(
        emitted_topics(&host)
            .iter()
            .filter(|topic| *topic == topics::AGENT_PRE_TURN)
            .count(),
        1
    );
    let done = host.done_events.lock().unwrap();
    assert_eq!(done.len(), 1);
    assert_eq!(done[0]["turn_id"], parked.turn_id);
    assert_eq!(done[0]["error_code"], "http_429");
    assert_eq!(done[0]["account_id"], "selected-account");
}

#[test]
fn pre_turn_abort_defers_prompt_until_a_turn_can_run() {
    let host = FakeHost::default();
    *host.pre_turn_override.lock().unwrap() =
        Some((model_config(), Some("no accounts".to_owned())));
    let aborted = block_on(driver::run_turn(&host, request(4, None))).unwrap();
    assert_eq!(
        aborted.phase,
        LoopPhase::Failed {
            error: "no accounts".to_owned()
        }
    );
    assert_eq!(aborted.steps_executed, 0);
    assert!(requests(&host).is_empty());
    assert!(
        !emitted_topics(&host)
            .iter()
            .any(|topic| topic == topics::AGENT_SYSTEM_PROMPT)
    );
    assert_eq!(event_kinds(&host), ["user_message", "error"]);
    assert_eq!(
        host.done_events.lock().unwrap()[0]["error_code"],
        "turn_aborted"
    );

    host.completions
        .lock()
        .unwrap()
        .push_back(response("ok", Vec::new()));
    let mut next = request(4, None);
    next.prompt = "try again".to_owned();
    let completed = block_on(driver::run_turn(&host, next)).unwrap();
    assert!(matches!(completed.phase, LoopPhase::Completed { .. }));
    let reqs = requests(&host);
    assert_eq!(reqs[0].messages.len(), 2);
    assert_eq!(reqs[0].messages[0].role, "system");
    assert_eq!(reqs[0].messages[1].content, "try again");
}

#[test]
fn resume_cannot_run_an_aborted_turn_after_user_event_append_fails() {
    let host = FakeHost {
        user_append_fails: true.into(),
        ..Default::default()
    };
    *host.pre_turn_override.lock().unwrap() =
        Some((model_config(), Some("no accounts".to_owned())));
    let error = block_on(driver::run_turn(&host, request(4, None))).unwrap_err();
    assert_eq!(error.code, "append_failed");
    let resumed = block_on(driver::resume(
        &host,
        ResumeReq {
            session_id: "session".to_owned(),
            step_budget: None,
        },
    ))
    .unwrap();
    assert_eq!(
        resumed.phase,
        LoopPhase::Failed {
            error: "no accounts".to_owned()
        }
    );
    assert_eq!(resumed.steps_executed, 0);
    assert!(requests(&host).is_empty());
}

#[test]
fn an_error_after_an_abort_does_not_admit_the_original_request() {
    let host = FakeHost {
        later_pre_turn_interceptor_fails: true.into(),
        ..Default::default()
    };
    *host.pre_turn_override.lock().unwrap() =
        Some((model_config(), Some("no accounts".to_owned())));
    let error = block_on(driver::run_turn(&host, request(4, None))).unwrap_err();
    assert_eq!(error.code, "pre_turn_hook");
    assert!(host.checkpoint.lock().unwrap().is_none());
    assert!(requests(&host).is_empty());
}
