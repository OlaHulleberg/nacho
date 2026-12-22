use std::sync::Mutex;

use nacho_contracts::session::SessionEvent;
use serde_json::{Value, json};

use super::{FakeHost, block_on, projects, provider_state, render, runtimes, tool_event};
use crate::{events, providers};

fn history(input: &[SessionEvent]) -> Value {
    let providers = block_on(providers::load(&FakeHost::default()));
    json!(events::build(input, &Default::default(), &providers))
}

fn assert_thought(row: &Value, seq: u64, text: &str) {
    assert_eq!(row["type"], "collapsible");
    assert_eq!(row["id"], format!("thought-sess-tools-{seq}"));
    assert_eq!(row["default_open"], false);
    assert_eq!(row["title"], text);
    assert_eq!(row["children"][0]["children"][0]["content"], text);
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
    assert_thought(&rows[0], 2, "First");
    assert_eq!(rows[1]["children"][0]["content"], "Checking");
    assert_eq!(rows[2]["children"][0]["title"], "lib.rs");
    assert_thought(&rows[3], 6, "Second");
    assert_eq!(rows[4]["style"]["hover_timestamp_ms"], 181500);
    assert_thought(&rows[4]["children"][0], 7, "Last");
    assert!(!work.to_string().contains("msg-fork"));
    assert_eq!(items[1]["children"][0]["content"], "Done");
    assert!(items[1].to_string().contains("msg-fork-7"));
}

#[test]
fn hover_times_follow_individual_blocks_through_nested_groups() {
    let timed = |seq, kind, mut payload: Value| {
        payload["timestamp_ms"] = json!(1_709_251_200_000_u64 + seq * 1000);
        tool_event(seq, kind, payload)
    };
    let tree = history(&[
        timed(1, "user_message", json!({"content":"Check"})),
        timed(2, "reasoning_summary", json!({"content":"First"})),
        timed(3, "assistant_message", json!({"content":"Checking"})),
        timed(4, "tool_call", json!({"call_id":"a", "name":"read_file"})),
        timed(5, "tool_call", json!({"call_id":"b", "name":"read_file"})),
        timed(6, "tool_result", json!({"call_id":"a","result":{"ok":true}})),
        timed(7, "tool_result", json!({"call_id":"b","result":{"ok":true}})),
        timed(8, "assistant_message", json!({"content":"Done"})),
    ]);
    let check = |node: &Value, seq: u64| {
        assert_eq!(node["style"]["hover_timestamp_ms"], 1_709_251_200_000_u64 + seq * 1000);
    };
    check(&tree[0], 1);
    let work = &tree[1]["children"][0];
    check(work, 1);
    let rows = &work["children"][0]["children"];
    check(&rows[0], 2);
    assert_thought(&rows[0]["children"][0], 2, "First");
    check(&rows[1], 3);
    let group = &rows[2]["children"][0];
    check(group, 4);
    let files = &group["children"][0]["children"];
    check(&files[0], 4);
    check(&files[1], 5);
    check(&tree[1]["children"][1], 8);
    assert!(tree.to_string().contains("msg-fork-8"));
    assert!(tree.to_string().contains("msg-link-1"));
}

#[test]
fn a_mixed_history_does_not_pass_group_times_to_untimed_calls() {
    let events = [
        tool_event(1, "user_message", json!({"content":"Check", "timestamp_ms":1000})),
        tool_event(2, "tool_call", json!({"name":"read_file", "call_id":"a", "timestamp_ms":2000})),
        tool_event(3, "tool_call", json!({"name":"read_file", "call_id":"b"})),
        tool_event(4, "cancelled", json!({"timestamp_ms":4000})),
    ];
    let tree = history(&events);
    let work = &tree[1]["children"][0];
    assert_eq!(work["title"], "Worked for 3s");
    let group = &work["children"][0]["children"][0];
    assert_eq!(group["title"], "Read 2 files");
    assert_eq!(group["children"][0]["style"]["hover_timestamp_ms"], 2000);
    assert_eq!(group["children"][1]["id"], "tool-b");
    assert_eq!(tree[1]["children"][1]["style"]["hover_timestamp_ms"], 4000);
}

#[test]
fn no_hover_time_is_invented_for_legacy_or_invalid_events() {
    let tree = history(&[
        tool_event(1, "user_message", json!({"content":"Old"})),
        tool_event(2, "reasoning_summary", json!({"content":"First", "timestamp_ms":0})),
        tool_event(3, "tool_call", json!({"name":"run_command","timestamp_ms":"unknown"})),
        tool_event(4, "cancelled", json!({"timestamp_ms":u64::MAX})),
    ]);
    assert!(!tree.to_string().contains("hover_timestamp_ms"));
}

#[test]
fn long_thoughts_have_a_bounded_preview_and_scrollable_full_markdown() {
    let text = format!(
        "**Checking `state`**   {}\n\nLast line",
        "🌱".repeat(12_000)
    );
    let tree = history(&[
        tool_event(1, "user_message", json!({"content":"Check"})),
        tool_event(2, "reasoning_summary", json!({"content":"  \n "})),
        tool_event(3, "reasoning_summary", json!({"content":text})),
        tool_event(4, "assistant_message", json!({"content":"Done"})),
    ]);
    let work = &tree[1]["children"][0]["children"];
    assert_eq!(work.as_array().unwrap().len(), 1);
    let preview = work[0]["title"].as_str().unwrap();
    assert!(preview.starts_with("Checking state 🌱"));
    assert!(preview.ends_with('…'));
    assert!(preview.chars().count() <= 160);
    let body = &work[0]["children"][0];
    assert_eq!(body["type"], "scroll");
    assert_eq!(body["style"]["max_height"], 384);
    assert_eq!(body["children"][0]["type"], "markdown");
    assert_eq!(body["children"][0]["content"], text);
}

#[test]
fn preview_uses_the_heading_without_repeating_the_next_paragraph() {
    let tree = history(&[
        tool_event(1, "user_message", json!({"content":"Check"})),
        tool_event(
            2,
            "reasoning_summary",
            json!({"content":"### **Check** `filters`\n\nDetails"}),
        ),
    ]);
    let row = &tree[1]["children"][0];
    assert_eq!(row["title"], "Check filters");
    assert_eq!(row["default_open"], false);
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
    assert!(live.contains("thought-sess-tools-4"));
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
