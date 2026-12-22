#![allow(clippy::expect_used)]

use std::sync::Mutex;

use serde_json::{Value, json};

use super::{FakeHost, action, projects, provider_state, runtimes};
use crate::host::HostError;

fn ready_host(reply: Option<Result<Value, HostError>>) -> FakeHost {
    FakeHost {
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        command_reply: Mutex::new(reply),
        ..FakeHost::default()
    }
}

fn send(host: &FakeHost, text: &str) -> nacho_contracts::ui::UiActionRes {
    action(host, "send_prompt", json!({ "fields": { "prompt": text } }))
}

fn turn_prompts(host: &FakeHost) -> Vec<String> {
    host.runtime_turns
        .lock()
        .expect("turns")
        .iter()
        .map(|turn| turn.prompt.clone())
        .collect()
}

#[test]
fn registered_command_prompt_replaces_the_text_and_runs_a_turn() {
    let host = ready_host(Some(Ok(
        json!({ "found": true, "prompt": "expanded prompt" }),
    )));
    let response = send(&host, "/swarm ship the release");
    assert!(response.ok);
    assert_eq!(turn_prompts(&host), vec!["expanded prompt".to_owned()]);
    let requests = host.command_requests.lock().expect("requests");
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["name"], "swarm");
    assert_eq!(requests[0]["args"], "ship the release");
    assert!(
        requests[0]["session_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
    );
    assert_eq!(
        host.studio()["selected_session_id"],
        requests[0]["session_id"]
    );
}

#[test]
fn command_without_arguments_sends_empty_args() {
    let host = ready_host(Some(Ok(json!({ "found": true, "prompt": "p" }))));
    send(&host, "  /swarm  ");
    let requests = host.command_requests.lock().expect("requests");
    assert_eq!(requests[0]["name"], "swarm");
    assert_eq!(requests[0]["args"], "");
}

#[test]
fn unknown_command_is_sent_to_the_model_unchanged() {
    let host = ready_host(Some(Ok(json!({ "found": false }))));
    let response = send(&host, "/x do something");
    assert!(response.ok);
    assert_eq!(turn_prompts(&host), vec!["/x do something".to_owned()]);
}

#[test]
fn text_without_a_leading_slash_never_asks_the_registry() {
    let host = ready_host(Some(Ok(json!({ "found": true, "prompt": "nope" }))));
    send(&host, "review /usr/bin please");
    assert!(host.command_requests.lock().expect("requests").is_empty());
    assert_eq!(
        turn_prompts(&host),
        vec!["review /usr/bin please".to_owned()]
    );
}

#[test]
fn missing_registry_sends_the_text_unchanged() {
    let host = ready_host(None);
    let response = send(&host, "/swarm goal");
    assert!(response.ok);
    assert_eq!(turn_prompts(&host), vec!["/swarm goal".to_owned()]);
}

#[test]
fn failing_registry_sends_the_text_unchanged() {
    let host = ready_host(Some(Err(HostError::new("storage", "kv_list failed"))));
    let response = send(&host, "/swarm goal");
    assert!(response.ok);
    assert_eq!(turn_prompts(&host), vec!["/swarm goal".to_owned()]);
}

#[test]
fn handled_command_starts_no_turn_and_shows_its_banner() {
    let host = ready_host(Some(Ok(json!({ "found": true, "banner": "compacted" }))));
    let response = send(&host, "/compact");
    assert!(response.ok);
    assert!(turn_prompts(&host).is_empty());
    assert_eq!(host.studio()["status_banner"], "compacted");
}

#[test]
fn handled_command_without_banner_clears_the_banner() {
    let host = ready_host(Some(Ok(json!({ "found": true }))));
    host.seed_studio(json!({ "status_banner": "old" }));
    let response = send(&host, "/compact");
    assert!(response.ok);
    assert!(turn_prompts(&host).is_empty());
    assert_eq!(host.studio()["status_banner"], Value::Null);
}

#[test]
fn owner_error_is_shown_and_starts_no_turn() {
    let host = ready_host(Some(Ok(
        json!({ "found": true, "error": "title must not be empty" }),
    )));
    let response = send(&host, "/swarm goal");
    assert!(!response.ok);
    assert!(turn_prompts(&host).is_empty());
    assert_eq!(host.studio()["status_banner"], "title must not be empty");
}

#[test]
fn prompt_typed_during_a_running_turn_is_steered_not_run_as_a_command() {
    let host = ready_host(Some(Ok(json!({ "found": true, "prompt": "expanded" }))));
    *host.running.lock().expect("running") = true;
    host.seed_studio(json!({ "selected_session_id": "sess-run" }));
    let response = send(&host, "/swarm goal");
    assert!(response.ok);
    assert!(host.command_requests.lock().expect("requests").is_empty());
    assert!(turn_prompts(&host).is_empty());
    let calls = host.runtime_followups.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["op"]["mode"], "interrupt");
    assert_eq!(calls[0]["op"]["content"], "/swarm goal");
}

#[test]
fn paths_starting_with_a_slash_never_ask_the_registry() {
    for text in ["/etc/hosts", "/api/v1", "/usr/bin is missing", "/ alone"] {
        let host = ready_host(Some(Ok(json!({ "found": true, "prompt": "nope" }))));
        send(&host, text);
        assert!(
            host.command_requests.lock().expect("requests").is_empty(),
            "{text}"
        );
        assert_eq!(turn_prompts(&host), vec![text.to_owned()]);
    }
}

#[test]
fn handler_error_never_forwards_the_raw_text() {
    let host = ready_host(Some(Ok(json!({ "found": true, "error": "boom" }))));
    let response = send(&host, "/swarm goal");
    assert!(!response.ok);
    assert!(turn_prompts(&host).is_empty());
    assert_eq!(host.studio()["status_banner"], "boom");
}
