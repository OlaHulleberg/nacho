use super::*;
use serde_json::json;

fn event(kind: &str, payload: Value) -> SessionEvent {
    SessionEvent {
        session_id: "thread".into(),
        seq: 1,
        kind: kind.into(),
        payload,
    }
}

#[test]
fn messages_filter_internal_events_and_keep_visible_attachments() {
    let history = [
        event("user_message", json!({"content":"wake", "internal":true})),
        event(
            "user_message",
            json!({"content":"[Delegated Subagent Results] secret"}),
        ),
        event(
            "user_message",
            json!({"images":[{"name":"cat.jpg","data_base64":"hidden"}]}),
        ),
        event("context_updated", json!({"prompt_tokens":123})),
        event("assistant_attachment", json!({"name":"review.txt"})),
        event("assistant_message", json!({"content":"Done"})),
    ];
    let rows = project(&history, "Done");
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].kind, Kind::User);
    assert_eq!(rows[0].blocks, [Block::Note("Image · cat.jpg".into())]);
    assert_eq!(rows[1].title, "File · review.txt");
    assert_eq!(rows[2].kind, Kind::Assistant);
    assert_eq!(rows[2].blocks, [Block::Text("Done".into())]);
}

#[test]
fn draft_preserves_unfinished_code_and_multibyte_text() {
    let rows = project(
        &[],
        "Résumé\r\n```rust\r\n  let π = 3;\r\n```\nThen\n~~~diff\n- old\n+ new",
    );
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].blocks,
        [
            Block::Text("Résumé".into()),
            Block::code("rust", "  let π = 3;"),
            Block::Text("Then".into()),
            Block::code("diff", "- old\n+ new"),
        ]
    );
    assert_eq!(preview("a🚀z", 3, 1), "a…");
    assert_eq!(preview("x\ny\nz", 100, 2), "x\ny…");
    assert!(project(&[], " \n ").is_empty());
}

#[test]
fn parallel_tools_match_results_by_id_and_allow_reuse() {
    let edit = event(
        "tool_call",
        json!({"call_id":"a", "name":"edit_file",
        "arguments":{"path":"x.rs","old_text":"old","new_text":"new"}}),
    );
    let shell = event(
        "tool_call",
        json!({"call_id":"b", "name":"run_command",
        "arguments":{"command":"check"}}),
    );
    let history = [
        edit.clone(),
        edit,
        shell.clone(),
        event(
            "tool_result",
            json!({"call_id":"b", "result":{"exit_code":2,"stderr":"invalid"}}),
        ),
        event(
            "tool_result",
            json!({"call_id":"a", "ok":true,"result":{"additions":1,"deletions":1}}),
        ),
        shell,
        event(
            "tool_pending",
            json!({"call_id":"b", "summary":"Allow this operation?"}),
        ),
    ];
    let rows = project(&history, "");
    assert_eq!(rows.len(), 3);
    assert!(rows[0].title.contains("+1 −1"));
    assert_eq!(rows[0].blocks[1], Block::code("diff", "- old\n+ new"));
    assert_eq!(rows[1].kind, Kind::Failure);
    assert_eq!(
        rows[1].blocks,
        [Block::code("shell", "check"), Block::code("", "invalid")]
    );
    assert!(rows[2].title.contains("Awaiting approval"));
    assert_eq!(
        rows[2].blocks[1],
        Block::Note("Allow this operation?".into())
    );
}

#[test]
fn finished_tools_do_not_retain_pending_status_or_unbounded_output() {
    let history = [
        event("tool_call", json!({"call_id":"a", "name":"read_file"})),
        event(
            "tool_pending",
            json!({"call_id":"a","summary":"Please approve"}),
        ),
        event(
            "tool_result",
            json!({"call_id":"a","result":{"ok":true,"output":"line\n".repeat(5000)}}),
        ),
        event("tool_call", json!({"call_id":"b", "name":"check"})),
        event("cancelled", json!({})),
        event("error", json!({"content":"Disconnected"})),
    ];
    let rows = project(&history, "");
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0].kind, Kind::Tool);
    assert!(
        matches!(rows[0].blocks.as_slice(), [Block::Code { text, .. }] if text.lines().count()==10 && text.ends_with('…'))
    );
    assert!(rows[1].title.contains("Stopped"));
    assert_eq!(rows[2].kind, Kind::Note);
    assert_eq!(rows[3].blocks, [Block::Note("Disconnected".into())]);
}
