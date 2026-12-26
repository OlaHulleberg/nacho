#![allow(clippy::unwrap_used)]

use nacho_contracts::topics;
use nacho_contracts::ui::{UiNode, UiPatchEvent, apply_patch_ops};
use serde_json::{Value, json};
use std::sync::Mutex;

use super::{FakeHost, block_on, provider_state, render, runtimes, tool_event};
use crate::chat;

const ID: &str = "sess-tools";

fn working(detail: Option<&str>) -> FakeHost {
    let host = FakeHost {
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        running: Mutex::new(true),
        turn_detail: detail.map(str::to_owned),
        ..Default::default()
    };
    host.seed_studio(json!({"selected_session_id": ID}));
    append(
        &host,
        "user_message",
        json!({"content":"Run tests", "timestamp_ms": 12345}),
    );
    host
}

fn append(host: &FakeHost, kind: &str, payload: Value) {
    let mut all = host.events.lock().unwrap();
    let events = all.entry(ID.into()).or_default();
    events.push(tool_event(events.len() as u64 + 1, kind, payload));
}

fn activity_nodes(node: &UiNode) -> Option<(&UiNode, &UiNode)> {
    let UiNode::Box { children, .. } = node else {
        return None;
    };
    for window in children.windows(3) {
        if let [
            chat @ UiNode::Scroll { id, .. },
            row @ UiNode::Box { style, .. },
            UiNode::Box { style: dock, .. },
        ] = window
            && id == "chat-scroll"
            && style.key.as_deref() == Some("conversation-activity")
            && dock.key.as_deref() == Some("conversation-input")
        {
            return Some((chat, row));
        }
    }
    children.iter().find_map(activity_nodes)
}

fn assert_activity(root: &UiNode, thinking: Option<&str>) {
    let (chat, pinned) = activity_nodes(root).unwrap();
    let timer = json!(pinned).to_string();
    assert!(timer.contains("Working for "));
    assert!(timer.contains("turn-elapsed-sess-tools-12345"));
    assert!(!timer.contains("Thinking"));
    assert!(!timer.contains("\"spinner\""));
    let chat = json!(chat).to_string();
    assert_eq!(
        chat.matches("\"spinner\"").count(),
        usize::from(thinking.is_some())
    );
    if let Some(label) = thinking {
        assert!(chat.contains(&format!("\"label\":\"{label}\"")));
        assert!(!timer.contains(label));
    }
}

#[test]
fn working_stays_pinned_but_thinking_yields_to_commands_and_output() {
    let host = working(Some("Thinking..."));
    let (root, _) = block_on(chat::stage_with_frame(&host, None)).unwrap();
    assert_activity(&root, Some("Thinking..."));

    append(
        &host,
        "tool_call",
        json!({"name":"run_command","call_id":"cmd"}),
    );
    let (root, _) = block_on(chat::stage_with_frame(&host, None)).unwrap();
    assert_activity(&root, None);
    assert!(json!(root).to_string().contains("\"running\""));

    append(
        &host,
        "tool_result",
        json!({"call_id":"cmd", "result":{"ok":true}}),
    );
    let (root, mut frame) = block_on(chat::stage_with_frame(&host, None)).unwrap();
    assert_activity(&root, Some("Thinking..."));
    frame.live.markdown = Some("Passed".into());
    let reply = chat::assemble_stage_from_frame(&frame);
    assert_activity(&reply, None);
    assert!(json!(reply).to_string().contains("Passed"));
    assert_eq!(host.timers.lock().unwrap().len(), 1);
}

#[test]
fn thought_preview_replaces_thinking_and_persists_in_the_transcript() {
    let mut host = working(Some("Thinking..."));
    let (root, _) = block_on(chat::stage_with_frame(&host, None)).unwrap();
    assert_activity(&root, Some("Thinking..."));
    host.turn_detail = Some("Thinking: Checking test output".into());
    let (root, _) = block_on(chat::stage_with_frame(&host, None)).unwrap();
    assert_activity(&root, Some("Checking test output"));
    assert!(!json!(root).to_string().contains("Thinking: "));

    append(
        &host,
        "reasoning_summary",
        json!({"content":"Checking test output\n\nLooking for failures."}),
    );
    append(&host, "assistant_message", json!({"content":"Passed"}));
    *host.running.lock().unwrap() = false;
    let settled = render(&host);
    assert!(!settled.contains("conversation-activity"));
    assert!(!settled.contains("\"spinner\""));
    assert!(settled.contains("\"id\":\"thought-sess-tools-2\""));
    assert!(settled.contains("\"title\":\"Checking test output\""));
    assert!(settled.contains("Looking for failures."));
}

#[test]
fn only_live_steps_fold_into_their_own_summary() {
    let host = working(None);
    append(
        &host,
        "reasoning_summary",
        json!({"content":"Checking tests"}),
    );
    append(
        &host,
        "assistant_message",
        json!({"content":"Passed","timestamp_ms":71245}),
    );
    let (root, _) = block_on(chat::stage_with_frame(&host, None)).unwrap();
    let (chat, pinned) = activity_nodes(&root).unwrap();
    assert!(!json!(pinned).to_string().contains("label_handoff"));
    let timeline = json!(chat).to_string();
    assert_eq!(
        timeline
            .matches(r#""target_id":"turn-work-sess-tools-1""#)
            .count(),
        1
    );
    assert!(!timeline.contains(r#""id":"turn-work-sess-tools-1""#));

    *host.running.lock().unwrap() = false;
    let settled = render(&host);
    assert!(settled.contains(r#""id":"turn-work-sess-tools-1""#));
    assert!(settled.contains("Worked for 58s"));
    assert!(!settled.contains("label_handoff"));
}

#[test]
fn operational_status_never_appears_in_the_spinner_or_the_timer() {
    for detail in [
        None,
        Some("Starting..."),
        Some("Running command..."),
        Some("Streaming..."),
        Some("Stopping..."),
        Some("Reconnecting..."),
    ] {
        let host = working(detail);
        let (root, _) = block_on(chat::stage_with_frame(&host, None)).unwrap();
        assert_activity(&root, None);
        if let Some(detail) = detail {
            assert!(!json!(root).to_string().contains(detail));
        }
    }
}

#[test]
fn clock_patches_only_its_turn_and_stops_when_idle() {
    let host = working(None);
    let (mut root, _) = block_on(chat::stage_with_frame(&host, None)).unwrap();
    host.emitted.lock().unwrap().clear();
    block_on(chat::clock::tick(&host));
    let (topic, body) = host.emitted.lock().unwrap().pop().unwrap();
    assert_eq!(topic, topics::UI_PATCH);
    let event: UiPatchEvent = serde_json::from_value(body).unwrap();
    assert_eq!(event.ops.len(), 1);
    assert!(apply_patch_ops(&mut root, &event.ops));

    append(
        &host,
        "user_message",
        json!({"steer_id":"steer","timestamp_ms": 13345}),
    );
    assert!(render(&host).contains("turn-elapsed-sess-tools-12345"));
    append(
        &host,
        "user_message",
        json!({"content":"Next","timestamp_ms": 22345}),
    );
    let (mut next, _) = block_on(chat::stage_with_frame(&host, None)).unwrap();
    assert!(!apply_patch_ops(&mut next, &event.ops));

    *host.running.lock().unwrap() = false;
    assert!(!render(&host).contains("conversation-activity"));
    host.emitted.lock().unwrap().clear();
    block_on(chat::clock::tick(&host));
    assert!(host.emitted.lock().unwrap().is_empty());
}

#[test]
fn clock_does_not_keep_ticking_after_unobserved_completion() {
    let host = working(None);
    assert!(render(&host).contains("Working for "));
    host.emitted.lock().unwrap().clear();
    host.timers.lock().unwrap().clear();
    host.kv_put(json!({"namespace":"loop_status", "key": ID, "value":{"running":false}}))
        .unwrap();
    block_on(chat::clock::tick(&host));
    assert!(host.emitted.lock().unwrap().is_empty());
    assert!(host.timers.lock().unwrap().is_empty());
}

#[test]
fn pending_input_suppresses_busy_status_and_missing_time_has_a_fallback() {
    let host = working(Some("Thinking..."));
    append(&host, "user_message", json!({"content":"Next"}));
    let ui = render(&host);
    assert!(ui.contains("Working…"));
    assert!(!ui.contains("Working for "));
    append(&host, "tool_call", json!({"name":"ask_user","call_id":"q"}));
    append(&host, "tool_pending", json!({"call_id":"q"}));
    assert!(!render(&host).contains("conversation-activity"));
}
