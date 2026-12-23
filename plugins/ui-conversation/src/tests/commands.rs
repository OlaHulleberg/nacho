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
fn handler_error_never_forwards_the_raw_text() {
    let host = ready_host(Some(Ok(json!({ "found": true, "error": "boom" }))));
    let response = send(&host, "/swarm goal");
    assert!(!response.ok);
    assert!(turn_prompts(&host).is_empty());
    assert_eq!(host.studio()["status_banner"], "boom");
}
