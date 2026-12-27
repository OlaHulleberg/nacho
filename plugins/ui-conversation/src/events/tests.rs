#![allow(clippy::unwrap_used)]

mod spawns;

use super::*;

fn event(seq: u64, kind: &str, payload: Value) -> SessionEvent {
    SessionEvent {
        session_id: "thread".into(),
        seq,
        kind: kind.into(),
        payload,
    }
}

fn render(events: &[SessionEvent], running: bool) -> String {
    render_expanded(events, running, &BTreeSet::new())
}

fn render_expanded(events: &[SessionEvent], running: bool, expanded: &BTreeSet<String>) -> String {
    let mut state = crate::providers::fallback();
    state.providers.push(
        serde_json::from_value(json!({
            "id":"acp_codex", "label":"Codex", "protocol":"acp", "icon":"mock-codex-logo",
            "default_base_url":"", "models":["small"], "key_source":"not_required"
        }))
        .unwrap(),
    );
    let providers = ProvidersView {
        state,
        voice: Default::default(),
        session_id: Some("thread".into()),
        pinned: Vec::new(),
        engine: None,
    };
    let sub = SubagentsInput {
        tasks: &[],
        expanded,
        now_ms: 1000,
    };
    let history = build_history(events, &BTreeMap::new(), &providers, sub, running);
    serde_json::to_string(&history.nodes).unwrap()
}

fn attach_call(seq: u64, id: &str) -> SessionEvent {
    event(
        seq,
        "tool_call",
        json!({"name":"attach_file","call_id":id,"arguments":{"path":"dist/chart.png"}}),
    )
}

fn attachment(seq: u64, id: &str) -> SessionEvent {
    event(
        seq,
        "assistant_attachment",
        json!({
            "session_id":"thread","id":id,"name":"chart.png",
            "mime_type":"image/png","size_bytes":41879
        }),
    )
}

#[test]
fn legacy_attachment_is_directly_openable_in_tool_run_and_again_in_final_reply() {
    let events = [
        event(1, "user_message", json!({"content":"Make a chart"})),
        attach_call(2, "chart"),
        attachment(3, "file"),
        event(
            4,
            "tool_result",
            json!({"call_id":"chart","result":{"ok":true}}),
        ),
        event(5, "assistant_message", json!({"content":"Here it is"})),
    ];
    for end in [3, 4] {
        let live = render(&events[..end], true);
        for expected in [
            "tool-run-2",
            "chart.png",
            "preview-2-file",
            "open-2-file",
            "open_download",
        ] {
            assert!(live.contains(expected), "{live}");
        }
        for unexpected in ["collapsible", "attach_file", "download_file", "Attachments"] {
            assert!(!live.contains(unexpected), "{live}");
        }
    }
    let done = render(&events, false);
    let (work, reply) = done.split_once("Here it is").unwrap();
    assert!(work.contains("open-2-file"));
    assert!(!work.contains("tool-chart"));
    assert!(reply.contains("attachments-5"));
    assert!(reply.contains("open-5-file"));
    assert_eq!(done.matches("open_download").count(), 2);
    assert_eq!(done.matches("download_file").count(), 1);
}

#[test]
fn interleaved_attachments_use_call_ids_and_do_not_guess_between_identical_names() {
    let mut events = [
        attach_call(1, "a"),
        attach_call(2, "b"),
        attachment(3, "second"),
        attachment(4, "first"),
    ];
    assert!(!render(&events, true).contains("open_download"));
    events[2].payload["call_id"] = json!("b");
    events[3].payload["call_id"] = json!("a");
    let live = render(&events, true);
    assert!(live.contains("open-1-first"));
    assert!(live.contains("open-2-second"));
}

#[test]
fn expired_files_have_no_open_action_and_failed_calls_keep_their_error() {
    let mut file = attachment(2, "file");
    file.payload["expires_at_ms"] = json!(1);
    let events = [
        attach_call(1, "a"),
        file,
        attach_call(3, "b"),
        event(
            4,
            "tool_result",
            json!({"call_id":"b","result":{"ok":false,"output":"missing file"}}),
        ),
    ];
    let rendered = render(&events, true);
    assert!(rendered.contains("Expired"));
    assert!(!rendered.contains("open_download"));
    assert!(rendered.contains("tool-b"));
    assert!(rendered.contains("missing file"));
}

#[test]
fn independent_sources_and_interleaved_calls_keep_arguments_progress_and_results() {
    let mut events = vec![
        event(1, "user_message", json!({"content":"hello"})),
        event(2, "tool_call", json!({"call_id":"a","name":"custom"})),
        event(
            3,
            "tool_call",
            json!({"call_id":"a","source":"external","tool":"custom"}),
        ),
        event(
            4,
            "tool_call",
            json!({"call_id":"b","source":"external","tool":"custom"}),
        ),
        event(
            5,
            "tool_update",
            json!({"call_id":"a","source":"external","tool":"custom","output_delta":"start "}),
        ),
        event(
            6,
            "tool_update",
            json!({"call_id":"a","source":"external","tool":"custom","output_delta":"here","arguments":{"path":"revised.rs"}}),
        ),
        event(
            7,
            "tool_result",
            json!({"call_id":"b","source":"external","tool":"custom","ok":false,"status":"failed","content":[{"type":"diff","path":"other.rs","newText":"correction"}]}),
        ),
        event(
            8,
            "tool_result",
            json!({"call_id":"a","result":{"ok":true,"output":"native result"}}),
        ),
    ];
    let live = render(&events, true);
    for expected in ["revised.rs", "start here", "native result", "correction"] {
        assert!(live.contains(expected), "{expected} missing: {live}");
    }
    events.push(event(9,"tool_update",json!({"call_id":"a","source":"external","tool":"custom","output_snapshot":"corrected output"})));
    let live = render(&events, true);
    assert!(live.contains("corrected output"));
    assert!(live.contains("revised.rs"));
    assert!(!live.contains("start here"));
    events.push(event(10,"tool_result",json!({"call_id":"a","source":"external","tool":"custom","ok":true,"status":"completed","output":"first result"})));
    let index = collect_tools(&events);
    assert_eq!(index.results.len(), 3);
    assert!(render(&events, false).contains("revised.rs"));
    assert_eq!(index.results[&3].output, "first result");
    assert_eq!(index.results[&4].ok, Some(false));
    assert!(index.duplicate_calls.is_empty());
    assert!(index.duplicate_ids.contains(&3));
}

fn activity(seq: u64, kind: &str, data: Value) -> SessionEvent {
    event(seq, "agent_activity", json!({"kind":kind,"data":data}))
}

fn routine_noise_entries() -> Vec<(&'static str, Value)> {
    vec![
        ("session_info", json!({"subtype":"status","status":"requesting"})),
        ("session_info", json!({"status":"requesting"})),
        ("integration", json!({"method":"startup","params":{"name":"computer","status":"starting"}})),
        ("integration", json!({"method":"startup","params":{"name":"nacho","status":"ready"}})),
        ("authentication", json!({"method":"updated","params":{"status":"workspaceRoutingReady"}})),
        ("authentication", json!({"state":"authenticated"})),
        ("configuration", json!({"configOptions":[{"id":"model","name":"Model","currentValue":"gemini-4-neon"}]})),
        ("configuration", json!({"model":"gemini-4-neon","mode":"default"})),
        ("commands", json!({"availableCommands":[{"name":"goal"},{"name":"compact"}]})),
        ("mode", json!({"currentModeId":"default"})),
        ("rate_limits", json!({"utilization":0.25})),
        ("cost", json!({"amount":0.05,"currency":"EUR"})),
        ("queue", json!({"count":2})),
        ("annotation", json!({"phase":"commentary","memoryCitation":{"source":"notes"}})),
        ("citation", json!({"citation":{"type":"char_location"}})),
        ("diff", json!({"diff":"diff --git a/a b/a"})),
        ("tool_summary", json!({"summary":"Ran 2 tools"})),
        ("suggestion", json!({"suggestion":"Try next"})),
        ("memory", json!({"message":"Recalled memory"})),
        ("checkpoint", json!({"message":"Saved checkpoint"})),
        ("resumed_turn", json!({"status":"completed"})),
        ("hook", json!({"hook_name":"SessionStart","outcome":"success","exit_code":0,"stdout":"ok"})),
        ("review", json!({"method":"item/autoApprovalReview/completed","params":{"status":"approved"}})),
        ("model", json!({"method":"model/verification","params":{"status":"verified"}})),
        ("task", json!({"subtype":"task_started","task_id":"t1","status":"running","description":"Working"})),
    ]
}

#[test]
fn routine_status_and_protocol_noise_leave_no_live_or_settled_history_rows() {
    let mut events = vec![event(1, "user_message", json!({"content":"hello"}))];
    for (i, (kind, data)) in routine_noise_entries().into_iter().enumerate() {
        events.push(activity(i as u64 + 2, kind, data));
    }
    let reply = event(events.len() as u64 + 1, "assistant_message", json!({"content":"hello back"}));
    events.push(reply.clone());
    let messages = [events[0].clone(), reply];
    for running in [true, false] {
        assert_eq!(render(&events, running), render(&messages, running));
    }
}

#[test]
fn actionable_status_updates_remain_visible() {
    let events = [
        activity(1, "session_info", json!({"level":"warning","message":"Session expiring"})),
        activity(2, "integration", json!({"method":"startup","params":{"name":"example","status":"failed","error":"Connection refused"}})),
        activity(3, "authentication", json!({"success":false})),
        activity(4, "authentication", json!({"method":"login","params":{"title":"Example","status":"Sign-in required"}})),
        activity(5, "hook", json!({"hook_name":"PreToolUse","outcome":"error","exit_code":1,"stderr":"Lint failed"})),
        activity(6, "review", json!({"method":"autoApprovalReview/strictReviewRequired","params":{"status":"requires_action","message":"Manual review required"}})),
        activity(7, "model", json!({"error":{"message":"Model unavailable"}})),
        activity(8, "task", json!({"task_id":"t1","status":"failed","message":"Background task failed"})),
    ];
    let text = render(&events, false);
    for expected in [
        "Session expiring",
        "Connection refused",
        "Sign-in failed",
        "Sign-in required",
        "Lint failed",
        "Manual review required",
        "Model unavailable",
        "Background task failed",
    ] {
        assert!(text.contains(expected), "{expected} missing: {text}");
    }
}

#[test]
fn plan_replacements_retries_notices_and_partial_answers_survive_settled_render() {
    let events = vec![
        event(1, "user_message", json!({"content":"do it"})),
        activity(
            2,
            "plan",
            json!({"plan":{"planId":"one","content":"initial"}}),
        ),
        activity(
            3,
            "plan",
            json!({"plan":{"planId":"two","content":"second"}}),
        ),
        activity(
            4,
            "plan",
            json!({"sessionUpdate":"plan_removed","planId":"one"}),
        ),
        activity(5, "retry", json!({"message":"retrying later"})),
        activity(6, "retry", Value::Null),
        activity(
            7,
            "commands",
            json!({"availableCommands":[{"name":"compact"}]}),
        ),
        activity(8, "notice", json!({"title":"Connection restored"})),
        event(9, "assistant_message", json!({"content":"partial answer"})),
        event(
            10,
            "error",
            json!({"content":"Token limit","stop":{"reason":"max_tokens"}}),
        ),
    ];
    let text = render(&events, false);
    for expected in [
        "second",
        "Connection restored",
        "partial answer",
        "Response truncated at the token limit",
    ] {
        assert!(text.contains(expected), "{expected} missing: {text}");
    }
    assert!(!text.contains("/compact"));
    assert!(!text.contains("initial"));
    assert!(!text.contains("retrying later"));
    assert!(!text.contains("Request failed"));
    let partial = render(&events[8..], false);
    assert!(!partial.contains("turn-work"));
}

#[test]
fn tool_and_message_images_have_a_renderable_source() {
    let image = json!({"type":"image","mimeType":"image/png","data":"aW1hZ2U="});
    let events = vec![
        event(
            1,
            "agent_activity",
            json!({"kind":"content","data":{"content":image}}),
        ),
        event(
            2,
            "tool_call",
            json!({"call_id":"a","source":"external","tool":"example"}),
        ),
        event(
            3,
            "tool_result",
            json!({"call_id":"a","source":"external","ok":true,"tool":"example","content":[{"type":"content","content":image}]}),
        ),
    ];
    assert_eq!(render(&events, false).matches("aW1hZ2U=").count(), 2);
}

fn child_events() -> Vec<SessionEvent> {
    let activity = |seq, kind: &str, data: Value| {
        event(
            seq,
            "agent_activity",
            json!({"operation_id":"x","kind":kind,"data":data}),
        )
    };
    vec![
        event(
            1,
            "assistant_message",
            json!({"operation_id":"x","segment_id":"a","content":"remove me"}),
        ),
        event(
            2,
            "assistant_message",
            json!({"operation_id":"y","segment_id":"a","content":"keep me"}),
        ),
        activity(
            3,
            "segment_revision",
            json!({"segment_id":"a","text":"corrected"}),
        ),
        activity(
            4,
            "subagent",
            json!({"childSessionId":"c","title":"Reviewer","status":"running"}),
        ),
        activity(
            5,
            "subagent",
            json!({"childSessionId":"c","update":{"content":{"text":"hello "}}}),
        ),
        activity(
            6,
            "subagent",
            json!({"childSessionId":"c","update":{"content":{"text":"world"}}}),
        ),
        activity(
            7,
            "subagent",
            json!({"childSessionId":"c","status":"completed"}),
        ),
        activity(
            8,
            "subagent",
            json!({"sessionId":"b","title":"Helper","state":{"state":"requires_action"}}),
        ),
    ]
}

#[test]
fn child_status_content_and_revisions_keep_distinct_owners() {
    let activity = |seq, kind: &str, data: Value| {
        event(
            seq,
            "agent_activity",
            json!({"operation_id":"x","kind":kind,"data":data}),
        )
    };
    let mut events = child_events();
    events.extend([
        activity(9, "authentication", json!({"state":"unauthenticated"})),
        activity(
            10,
            "session_message",
            json!({"sessionUpdate":"session_message_chunk","messageId":"m","content":{"text":"old content"}}),
        ),
        activity(
            11,
            "session_message",
            json!({"sessionUpdate":"session_message","messageId":"m","content":null}),
        ),
        activity(
            12,
            "compaction",
            json!({"compactionId":"a","status":"started"}),
        ),
        activity(
            13,
            "compaction",
            json!({"compactionId":"a","content":{"text":"first summary"}}),
        ),
        activity(
            14,
            "compaction",
            json!({"compactionId":"a","status":"completed","summary":[{"type":"text","text":"final summary"}]}),
        ),
    ]);
    let text = render(&events, true);
    for s in [
        "keep me",
        "corrected",
        "Reviewer",
        "hello world",
        "completed",
        "Helper",
        "requires_action",
        "Sign-in required",
        "final summary",
    ] {
        assert!(text.contains(s), "{s}: {text}");
    }
    for s in ["remove me", "first summary", "old content"] {
        assert!(!text.contains(s));
    }
}

#[test]
fn sparse_result_keeps_the_initial_tool_and_arguments_and_last_streamed_output() {
    let item = |seq, kind, mut data: Value| {
        data["source"] = json!("external");
        data["call_id"] = json!("one");
        event(seq, kind, data)
    };
    let events = [
        item(
            1,
            "tool_call",
            json!({"tool":"inspect_fixture","arguments":{"path":"original.rs"}}),
        ),
        item(2, "tool_update", json!({"output_delta":"check "})),
        item(3, "tool_update", json!({"output_delta":"complete"})),
        item(4, "tool_result", json!({"ok":true,"status":"completed"})),
    ];
    for end in [3, 4] {
        let view = render(&events[..end], end != 4);
        for expected in ["original.rs", "inspect_fixture", "check complete"] {
            assert!(view.contains(expected), "{expected} missing: {view}");
        }
    }
}

#[test]
fn subagent_completions_keep_event_order_snapshots_and_child_links() {
    let update = |seq, revision, state: &str, preview: &str| {
        event(
            seq,
            "delegated_task_updated",
            json!({
                "task_id":"task","child_session_id":"child","parent_session_id":"fork-source",
                "title":"Review","revision":revision,"work_state":state,"summary":preview,
                "started_at_ms":500,"finished_at_ms":1000 + seq
            }),
        )
    };
    let events = [
        event(1, "user_message", json!({"content":"start"})),
        update(2, 1, "working", "not ready"),
        update(3, 2, "waiting_for_children", "not finished"),
        event(4, "assistant_message", json!({"content":"before result"})),
        update(5, 3, "result_available", "first review"),
        update(6, 3, "result_available", "duplicate"),
        event(7, "assistant_message", json!({"content":"after result"})),
        update(8, 4, "working", "followup"),
        update(9, 5, "failed", "second review"),
        update(10, 3, "result_available", "stale"),
        update(11, 6, "cancelled", "stopped"),
        event(
            12,
            "user_message",
            json!({"content":"[Delegated Subagent Results] internal"}),
        ),
    ];
    for running in [true, false] {
        let view = render(&events, running);
        let at = |s: &str| view.find(s).unwrap();
        assert!(at("before result") < at("Subagent completed"));
        assert!(at("first review") < at("after result"));
        assert!(at("after result") < at("Subagent failed"));
        assert!(at("second review") < at("Subagent cancelled"));
        assert_eq!(view.matches("select_session").count(), 3);
        assert!(view.contains(r#""session_id":"child""#));
        assert!(view.contains(r#""hover_timestamp_ms":1005"#));
        for hidden in [
            "not ready",
            "not finished",
            "duplicate",
            "stale",
            "internal",
        ] {
            assert!(!view.contains(hidden), "{hidden}");
        }
    }
}

fn codex_web_search_sample_events() -> Vec<SessionEvent> {
    let sync_url = "https://raw.example.com/org/project/8564056dfebe5515658b4e9073b6bf4113836758/crates/app/src/app/sync.rs";
    let docs_url = "https://docs.example.com/guide/navigation/custom-back";
    let ext = |seq, kind, mut data: Value| {
        data["source"] = json!("external");
        data["operation_id"] = json!("op1");
        event(seq, kind, data)
    };
    vec![
        event(1, "user_message", json!({"content":"check android"})),
        ext(2, "tool_call", json!({"call_id":"w1","tool":"webSearch","kind":"webSearch","arguments":"","status":"in_progress"})),
        ext(3, "tool_call", json!({"call_id":"w2","tool":"webSearch","kind":"webSearch","arguments":"","status":"in_progress"})),
        ext(4, "tool_result", json!({
            "call_id":"w1","tool":"webSearch","kind":"webSearch","ok":true,"status":"completed",
            "arguments":sync_url,"detail":{"action":{"type":"openPage","url":sync_url}},
            "output":[{"domain":"raw.example.com","snippet":"Total lines: 858","type":"text_result","url":sync_url}]
        })),
        ext(5, "tool_result", json!({
            "call_id":"w2","tool":"webSearch","kind":"webSearch","ok":true,"status":"completed",
            "arguments":docs_url,"detail":{"action":{"type":"openPage","url":docs_url}},
            "output":[{"domain":"docs.example.com","snippet":"Custom back navigation","type":"text_result","url":docs_url}]
        })),
        event(6, "tool_call", json!({"call_id":"m1","name":"read_mailbox","arguments":{}})),
        event(7, "tool_result", json!({"call_id":"m1","ok":true,"result":{"ok":true,"summary":"Read 0 mailbox message(s)","output":"{}"}})),
        ext(8, "tool_call", json!({"call_id":"w3","tool":"web_search","kind":"webSearch","status":"in_progress"})),
        ext(9, "tool_result", json!({
            "call_id":"w3","tool":"web_search","kind":"webSearch","ok":true,"status":"completed",
            "arguments":{"action":"findInPage","pattern":"fn on_root_key_down","url":sync_url},
            "detail":{"action":{"type":"findInPage","pattern":"fn on_root_key_down","url":sync_url}},
            "output":[{"domain":"raw.example.com","snippet":"Total lines: 858","type":"text_result","url":sync_url}]
        })),
    ]
}

#[test]
fn codex_web_search_renders_integrated_rows_and_groups_contiguous_runs() {
    let events = codex_web_search_sample_events();
    let live = render(&events[..3], true);
    assert!(live.contains("Searching the web (2)"), "{live}");
    assert!(live.contains("\"trailing\":\"running\""), "{live}");
    assert!(!live.contains("\"title\":\"webSearch\""), "{live}");

    let done = render(&events, true);
    for expected in [
        "Opened 2 pages",
        "sync.rs, custom-back",
        "raw.example.com/…/app/sync.rs",
        "docs.example.com/guide/navigation/custom-back",
        "Total lines: 858",
        "fn on_root_key_down",
        "Read 0 mailbox message(s)",
    ] {
        assert!(done.contains(expected), "{expected} missing: {done}");
    }
    for unexpected in [
        "\"title\":\"webSearch\"",
        "\"trailing\":\"running\"",
        "\"subtitle\":\"completed\"",
        "\"type\":\"text_result\"",
    ] {
        assert!(!done.contains(unexpected), "{unexpected} found: {done}");
    }
}

#[test]
fn non_external_tool_result_without_nested_result_still_completes() {
    let events = vec![
        event(1, "user_message", json!({"content":"search"})),
        event(2, "tool_call", json!({"call_id":"w1","tool":"web_search","arguments":{"query":"rust gpui"}})),
        event(3, "tool_result", json!({"call_id":"w1","ok":true,"status":"completed","output":[{"title":"GPUI","domain":"docs.example.com","url":"https://docs.example.com","snippet":"Fast UI"}]})),
    ];
    let rendered = render(&events, true);
    assert!(rendered.contains("rust gpui"), "{rendered}");
    assert!(rendered.contains("1 result · docs.example.com"), "{rendered}");
    assert!(rendered.contains("\"trailing\":\"ok\""), "{rendered}");
    assert!(!rendered.contains("\"trailing\":\"running\""), "{rendered}");
}

#[test]
fn bound_mcp_wrapper_rows_are_hidden_while_third_party_mcp_and_search_web_render_cleanly() {
    let ext = |seq, kind, mut data: Value| {
        data["source"] = json!("external");
        data["operation_id"] = json!("op2");
        event(seq, kind, data)
    };
    let events = vec![
        event(1, "user_message", json!({"content":"check pr"})),
        ext(
            2,
            "tool_call",
            json!({"call_id":"m1","name":"call_mcp_tool","tool":"MCP Tool wait_thread","arguments":{"ServerName":"nacho","ToolName":"wait_thread"}}),
        ),
        event(3, "tool_call", json!({"call_id":"mcp-1","name":"wait_thread","arguments":{"thread_id":"sub-1"}})),
        event(4, "tool_result", json!({"call_id":"mcp-1","ok":true,"result":{"ok":true,"summary":"Thread sub-1 still running","output":"{}"}})),
        ext(
            5,
            "tool_call",
            json!({"call_id":"m2","name":"call_mcp_tool","tool":"MCP Tool create_issue","arguments":{"ServerName":"tracker","ToolName":"create_issue"}}),
        ),
        ext(6, "tool_result", json!({"call_id":"m2","name":"call_mcp_tool","ok":true,"status":"completed"})),
        ext(7, "tool_call", json!({"call_id":"s1","name":"search_web","arguments":{"query":"nacho acp"}})),
        ext(8, "tool_result", json!({"call_id":"s1","name":"search_web","ok":true,"status":"completed","output":"Found docs"})),
    ];
    let rendered = render(&events, true);
    for expected in [
        "Thread sub-1 still running",
        "create_issue",
        "tracker",
        "nacho acp",
        "Found docs",
    ] {
        assert!(rendered.contains(expected), "{expected} missing: {rendered}");
    }
    assert!(!rendered.contains("\"id\":\"tool-m1\""), "{rendered}");
    assert!(!rendered.contains("\"title\":\"call_mcp_tool\""), "{rendered}");
    assert!(!rendered.contains("MCP Tool wait_thread"), "{rendered}");
    assert!(!rendered.contains("\"trailing\":\"running\""), "{rendered}");
}

#[test]
fn unfinished_tools_render_stopped_when_turn_is_settled() {
    let events = vec![
        event(1, "user_message", json!({"content":"inspect project"})),
        event(2, "tool_call", json!({"call_id":"r1","name":"read_file","arguments":{"path":"a.rs"}})),
        event(3, "tool_call", json!({"call_id":"r2","name":"read_file","arguments":{"path":"b.rs"}})),
        event(4, "tool_call", json!({"call_id":"c1","name":"run_command","arguments":{"command":"ls","description":"Inspect project"}})),
        event(5, "tool_call", json!({"call_id":"w1","name":"web_search","arguments":{"query":"one"}})),
        event(6, "tool_call", json!({"call_id":"w2","name":"web_search","arguments":{"query":"two"}})),
    ];
    let active = render(&events, true);
    assert!(active.contains("\"trailing\":\"running\""), "{active}");
    assert!(active.contains("\"live\":true"), "{active}");

    let settled = render(&events, false);
    assert!(!settled.contains("\"trailing\":\"running\""), "{settled}");
    assert!(!settled.contains("\"live\":true"), "{settled}");
    assert!(settled.contains("\"trailing\":\"stopped\""), "{settled}");
}

const MAIL_REMINDER: &str =
    "You have 1 unread message in your mailbox. Use read_mailbox when ready.";

#[test]
fn mailbox_wakeups_render_as_timestamped_non_user_blocks() {
    let deferred = json!({"content": MAIL_REMINDER, "images": [], "audio": [], "attachments": []});
    let direct = json!({
        "content": MAIL_REMINDER.replace("1 unread message", "12 unread messages"),
        "agent": {"session_id": "peer", "title": "Reviewer"}
    });
    let structured = json!({
        "source": "mailbox_wakeup", "content": "New mail", "agent": {"session_id": "peer"}
    });
    for (mut payload, subtitle) in [
        (deferred, "1 unread message"),
        (direct, "Reviewer · 12 unread messages"),
        (structured, "peer"),
    ] {
        payload["timestamp_ms"] = json!(1234);
        let ui = render(&[event(7, "user_message", payload)], false);
        let nodes: Value = serde_json::from_str(&ui).unwrap();
        let row = &nodes[0];
        let style = &row["style"];
        assert_eq!(style["key"], "mailbox-wake-7");
        assert_eq!(style["axis"], "horizontal");
        assert_eq!(style["justify"], "end");
        assert_eq!(style["hover_timestamp_ms"], 1234);
        assert_eq!(row["children"][0]["style"]["max_width"], 560);
        for expected in [
            r#""title":"Mailbox wakeup""#,
            &format!(r#""subtitle":"{subtitle}""#),
            r#"aria-label=\"Mailbox\""#,
            "mailbox-wake-thread-7-text",
        ] {
            assert!(ui.contains(expected), "{ui}");
        }
        for unexpected in [
            "user-turn-",
            "user_bubble",
            r#""title":"Agent""#,
            "msg-copy-",
        ] {
            assert!(!ui.contains(unexpected), "{ui}");
        }
    }
}

#[test]
fn mailbox_detection_rejects_prose_invalid_counts_and_extra_payloads() {
    let quote = event(
        1,
        "user_message",
        json!({"content": format!("Explain: {MAIL_REMINDER}")}),
    );
    assert!(render(&[quote], false).contains("user_bubble"));
    for invalid in [
        "0 unread messages",
        "01 unread message",
        "1 unread messages",
        "2 unread message",
    ] {
        let text = MAIL_REMINDER.replace("1 unread message", invalid);
        assert!(!mailbox::is_wakeup(&event(
            1,
            "user_message",
            json!({"content": text})
        )));
    }
    for field in ["automation", "images", "audio", "attachments"] {
        let mut payload = json!({"content": MAIL_REMINDER});
        payload[field] = if field == "automation" {
            json!({})
        } else {
            json!([{}])
        };
        assert!(!mailbox::is_wakeup(&event(1, "user_message", payload)));
    }
    let source = json!({"source": "mailbox_wakeup"});
    assert!(!mailbox::is_wakeup(&event(1, "assistant_message", source)));
}

#[test]
fn mailbox_wakeup_neither_switches_models_nor_offers_retry() {
    let events = [
        event(
            1,
            "user_message",
            json!({"content":"Hi","model":{"model":"first"}}),
        ),
        event(
            2,
            "user_message",
            json!({"content":MAIL_REMINDER,"model":{"model":"second"}}),
        ),
        event(3, "error", json!({"content":"Failed"})),
    ];
    assert!(!render(&events, false).contains("arrow-right"));
    assert!(retry_source(&events, 3).is_none());
}

#[test]
fn subagent_activity_updates_in_place_at_its_first_event() {
    let update = |seq, id: &str, status: &str| {
        event(
            seq,
            "agent_activity",
            json!({"kind":"subagent","data":{"childSessionId":id,"title":id,"status":status}}),
        )
    };
    let events = [
        update(1, "z", "working"),
        update(2, "a", "working"),
        update(3, "z", "finished"),
    ];
    for len in [2, 3] {
        let activity = activity::Activity::collect(&events[..len]);
        let rows: Vec<_> = events[..len]
            .iter()
            .filter_map(|e| activity.node(e))
            .collect();
        let rows = serde_json::to_value(rows).unwrap();
        assert_eq!(rows.as_array().unwrap().len(), 2);
        assert_eq!(rows[0]["id"], "activity-thread-1");
        assert_eq!(rows[1]["id"], "activity-thread-2");
        assert_eq!(
            rows[0]["subtitle"],
            if len == 2 {
                "z · working"
            } else {
                "z · finished"
            }
        );
    }
}
