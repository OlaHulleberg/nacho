use super::*;
use crate::cache::{ConversationCache, StreamEventOutcome};
use crate::chat;
use nacho_contracts::ui::{UiPatchOp, apply_patch_op};

fn host_for(calls: &[&str]) -> FakeHost {
    let host = FakeHost {
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        running: Mutex::new(true),
        ..FakeHost::default()
    };
    host.seed_studio(json!({"selected_session_id":"sess-tools"}));
    let events = calls
        .iter()
        .enumerate()
        .map(|(index, id)| {
            tool_event(
                index as u64 + 1,
                "tool_call",
                json!({
                    "call_id":id, "name":"run_command", "arguments":{"command":format!("echo {id}")}
                }),
            )
        })
        .collect();
    host.events
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert("sess-tools".into(), events);
    host
}

fn draft(host: &FakeHost, value: Value) {
    host.store
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(("exec_stream".into(), "sess-tools".into()), value);
}

fn find_card<'a>(node: &'a Value, id: &str) -> Option<&'a Value> {
    if node["id"] == id {
        return Some(node);
    }
    match node {
        Value::Object(map) => map.values().find_map(|n| find_card(n, id)),
        Value::Array(list) => list.iter().find_map(|n| find_card(n, id)),
        _ => None,
    }
}

#[test]
fn replay_only_fills_matching_live_cards_and_final_output_wins() {
    let host = host_for(&["one", "two"]);
    draft(&host, json!({"text":"ambiguous"}));
    assert!(!render(&host).contains("ambiguous"));
    draft(
        &host,
        json!({"call_id":"two","text":"partial","others":[{"call_id":"one","text":"other"}]}),
    );
    let live = render(&host);
    assert!(!live.contains("exec-live-stream") && !live.contains("Live output"));
    let root = serde_json::from_str(&live).unwrap();
    let card = find_card(&root, "tool-sess-tools-2-two").unwrap();
    assert_eq!(card["default_open"], false);
    assert_eq!(card["live"], true);
    assert_eq!(card["children"][0]["children"][0]["value"], "$ echo two");
    assert_eq!(card["children"][1]["value"], "partial");
    assert_eq!(live.matches("partial").count(), 1);
    let mut events = host.events.lock().unwrap();
    events.get_mut("sess-tools").unwrap().push(tool_event(3, "tool_result", json!({
        "call_id":"two","ok":false,"result":{"exit_code":2,"stderr":"bad input","backend_used":null}
    })));
    drop(events);
    let done = render(&host);
    let root = serde_json::from_str(&done).unwrap();
    let card = find_card(&root, "tool-sess-tools-2-two").unwrap();
    assert_eq!(card["default_open"], false);
    assert_eq!(card["trailing"], "failed");
    assert_eq!(card["children"][1]["value"], "bad input");
    assert_eq!(card["children"][2]["children"][0]["label"], "Failed");
    assert!(!done.contains("partial"));
    assert_eq!(
        find_card(&root, "tool-sess-tools-1-one").unwrap()["children"][1]["value"],
        "other"
    );
}

#[test]
fn incremental_patches_preserve_command_and_match_cached_render() {
    let host = host_for(&["first"]);
    let (mut root, frame) = block_on(chat::stage_with_frame(&host)).unwrap();
    let mut cache = ConversationCache::new();
    cache.store_frame(cache.version(), Some(frame));
    assert_eq!(
        cache.on_exec_output("other", Some("first"), "stale"),
        StreamEventOutcome::NoOp
    );
    assert_eq!(
        cache.on_exec_output("sess-tools", Some("other"), "wrong"),
        StreamEventOutcome::NoOp
    );
    let long = "é".repeat(8193);
    for (chunk, append) in [("a", true), ("b", true), (long.as_str(), false)] {
        let StreamEventOutcome::Patch(op) =
            cache.on_exec_output("sess-tools", Some("first"), chunk)
        else {
            panic!("expected code patch");
        };
        assert!(
            matches!(&op, UiPatchOp::SetCollapsibleCode { id, append: a, .. }
            if id == "tool-sess-tools-1-first" && *a == append)
        );
        assert!(apply_patch_op(&mut root, &op));
        let (_, _, frame) = cache.cached_tail_plan().unwrap();
        assert_eq!(root, chat::assemble_stage_from_frame(&frame));
    }
    let tree = json!(root);
    let card = find_card(&tree, "tool-sess-tools-1-first").unwrap();
    assert_eq!(card["children"][0]["children"][0]["value"], "$ echo first");
    assert_eq!(card["children"][1]["value"], "é".repeat(8192));
}

#[test]
fn untagged_legacy_output_requires_one_open_call_and_never_replaces_a_result() {
    let host = host_for(&["first"]);
    draft(&host, json!({"text":"legacy"}));
    let root = serde_json::from_str(&render(&host)).unwrap();
    assert_eq!(
        find_card(&root, "tool-sess-tools-1-first").unwrap()["children"][1]["value"],
        "legacy"
    );
    let mut events = host.events.lock().unwrap();
    events.get_mut("sess-tools").unwrap().push(tool_event(
        2,
        "tool_result",
        json!({
            "call_id":"first","result":{"exit_code":0,"stdout":"done"}
        }),
    ));
    drop(events);
    let done = render(&host);
    assert!(!done.contains("legacy"));
    let root = serde_json::from_str(&done).unwrap();
    let card = find_card(&root, "tool-sess-tools-1-first").unwrap();
    assert_eq!(card["children"][1]["value"], "done");
    assert_eq!(card["children"][2]["children"][0]["label"], "Success");
}

#[test]
fn reused_ids_and_switching_sessions_keep_code_output_scoped() {
    let host = host_for(&["same"]);
    let mut events = host.events.lock().unwrap();
    let log = events.get_mut("sess-tools").unwrap();
    log.push(tool_event(
        2,
        "tool_result",
        json!({"call_id":"same","result":{"output":"previous"}}),
    ));
    let mut call = tool_event(
        3,
        "tool_call",
        json!({
            "call_id":"same","name":"code_exec","arguments":{"language":"js","code":"console.log(1)"}
        }),
    );
    log.push(call.clone());
    call.session_id = "switched".into();
    events.insert("switched".into(), vec![call]);
    drop(events);
    draft(&host, json!({"call_id":"same","text":"current output"}));
    let root = serde_json::from_str(&render(&host)).unwrap();
    let card = find_card(&root, "tool-sess-tools-3-same").unwrap();
    assert_eq!(card["title"], "console.log(1)");
    assert!(card["icon"].as_str().unwrap().contains("Run code"));
    assert_eq!(
        card["children"][0]["children"][0]["value"],
        "console.log(1)"
    );
    assert_eq!(card["children"][1]["value"], "current output");
    assert_eq!(
        find_card(&root, "tool-sess-tools-1-same").unwrap()["children"][1]["value"],
        "previous"
    );
    host.seed_studio(json!({"selected_session_id":"switched"}));
    let switched = render(&host);
    assert!(!switched.contains("current output"));
    assert!(switched.contains("tool-switched-3-same"));
}

#[test]
fn described_commands_keep_their_identity_and_context_through_failure() {
    let host = host_for(&[]);
    let call = tool_event(
        1,
        "tool_call",
        json!({
            "call_id": "cmd", "name": "code_exec",
            "arguments": {"language":"sh", "description":"Run checks", "code":"make check"}
        }),
    );
    let mut log = host.events.lock().unwrap();
    log.get_mut("sess-tools").unwrap().push(call);
    drop(log);
    let root = serde_json::from_str(&render(&host)).unwrap();
    let live = find_card(&root, "tool-sess-tools-1-cmd").unwrap();
    assert_eq!(live["title"], "Run checks");
    assert!(live["icon"].as_str().unwrap().contains("Shell command"));
    assert_eq!(live["children"][0]["children"][0]["value"], "$ make check");
    assert_eq!(live["trailing"], "running");
    assert!(live["subtitle"].is_null());
    let mut log = host.events.lock().unwrap();
    log.get_mut("sess-tools").unwrap().push(tool_event(
        2,
        "tool_result",
        json!({"call_id":"cmd","result":{"exit_code":2,"backend_used":"container","stderr":"bad"}}),
    ));
    drop(log);
    let root = serde_json::from_str(&render(&host)).unwrap();
    let failed = find_card(&root, "tool-sess-tools-1-cmd").unwrap();
    assert_eq!(failed["title"], live["title"]);
    assert_eq!(failed["icon"], live["icon"]);
    assert_eq!(failed["subtitle"], "container · exit 2");
    assert_eq!(failed["trailing"], "failed");
    assert_eq!(failed["default_open"], false);
    assert_eq!(failed["children"][1]["value"], "bad");
}

#[test]
fn legacy_exec_previews_one_line_without_truncating_the_input() {
    let host = host_for(&[]);
    let code = format!("\n{}\nsecond line", "λ".repeat(120));
    let call = tool_event(
        1,
        "tool_call",
        json!({"call_id":"legacy","code":code,"language":"js"}),
    );
    let mut log = host.events.lock().unwrap();
    log.get_mut("sess-tools").unwrap().push(call);
    drop(log);
    let root = serde_json::from_str(&render(&host)).unwrap();
    let card = find_card(&root, "tool-sess-tools-1-legacy").unwrap();
    assert_eq!(card["title"], format!("{}…", "λ".repeat(95)));
    assert_eq!(card["children"][0]["children"][0]["value"], code);
    assert!(card["icon"].as_str().unwrap().contains("Run code"));
}
