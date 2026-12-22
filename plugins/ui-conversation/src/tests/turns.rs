use std::sync::Mutex;

use nacho_contracts::session::SessionEvent;
use serde_json::{Value, json};

use super::{FakeHost, block_on, projects, provider_state, render, runtimes, tool_event};
use crate::{events, providers};

fn history(input: &[SessionEvent]) -> Value {
    let providers = block_on(providers::load(&FakeHost::default()));
    json!(events::build(input, &Default::default(), &providers))
}

#[test]
fn work_keeps_summaries_and_commentary_in_order_but_not_the_reply() {
    let tree = history(&[
        tool_event(
            1,
            "user_message",
            json!({"content":"Check", "timestamp_ms":500}),
        ),
        tool_event(2, "reasoning_summary", json!({"content":"First"})),
        tool_event(3, "assistant_message", json!({"content":"Checking"})),
        tool_event(
            4,
            "tool_call",
            json!({"call_id":"c", "name":"read_file", "arguments":{"path":"lib.rs"}}),
        ),
        tool_event(
            5,
            "tool_result",
            json!({"call_id":"c", "result":{"ok":true}}),
        ),
        tool_event(6, "reasoning_summary", json!({"content":"Second"})),
        tool_event(
            7,
            "assistant_message",
            json!({"content":"Done", "reasoning_summary":"Last", "timestamp_ms":181500}),
        ),
        tool_event(8, "context_updated", json!({"prompt_tokens": 20})),
    ]);
    let items = tree[1]["children"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    let work = &items[0];
    assert_eq!(work["type"], "collapsible");
    assert_eq!(work["id"], "turn-work-sess-tools-1");
    assert_eq!(work["title"], "Worked for 3m 1s");
    assert_eq!(work["default_open"], false);
    let rows = &work["children"];
    assert_eq!(rows[0]["value"], "First");
    assert_eq!(rows[1]["children"][0]["content"], "Checking");
    assert_eq!(rows[2]["children"][0]["title"], "lib.rs");
    assert_eq!(rows[3]["value"], "Second");
    assert_eq!(rows[4]["value"], "Last");
    assert!(!work.to_string().contains("msg-fork"));
    assert_eq!(items[1]["children"][0]["content"], "Done");
    assert!(items[1].to_string().contains("msg-fork-7"));
}

#[test]
fn latest_work_folds_when_running_stops_without_another_event() {
    let host = FakeHost {
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        running: Mutex::new(true),
        ..Default::default()
    };
    host.seed_studio(json!({"selected_session_id": "sess-tools"}));
    host.events.lock().unwrap().insert(
        "sess-tools".into(),
        vec![
            tool_event(1, "user_message", json!({"content":"Previous"})),
            tool_event(
                2,
                "assistant_message",
                json!({"content":"A", "reasoning_summary":"Earlier"}),
            ),
            tool_event(3, "user_message", json!({"content":"Next"})),
            tool_event(4, "reasoning_summary", json!({"content":"Still working"})),
            tool_event(5, "assistant_message", json!({"content":"B"})),
        ],
    );
    let live = render(&host);
    assert!(live.contains("turn-work-sess-tools-1"));
    assert!(live.contains("Still working"));
    assert!(!live.contains("turn-work-sess-tools-3"));
    *host.running.lock().unwrap() = false;
    let done = render(&host);
    assert!(done.contains("turn-work-sess-tools-3"));
    assert_eq!(done.matches(r#""title":"Worked""#).count(), 2);
}

#[test]
fn no_empty_or_unfinished_folds() {
    let tree = history(&[
        tool_event(1, "user_message", json!({"content":"Hello"})),
        tool_event(2, "assistant_message", json!({"content":"Hi"})),
        tool_event(3, "user_message", json!({"content":"Check"})),
        tool_event(4, "assistant_message", json!({"content":"Looking"})),
        tool_event(5, "tool_call", json!({"call_id":"c","name":"read_file"})),
    ]);
    assert!(!tree.to_string().contains("turn-work-"));
    assert!(events::has_active_tool(
        &serde_json::from_value::<Vec<_>>(tree).unwrap()
    ));
}
