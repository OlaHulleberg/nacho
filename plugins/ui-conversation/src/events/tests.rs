use std::collections::{BTreeMap, BTreeSet};

use nacho_contracts::orchestration::{TaskContext, TaskView, WorkState};
use nacho_contracts::session::SessionEvent;
use nacho_contracts::ui::UiNode;
use nacho_contracts::voice::VoiceStatus;
use serde_json::{Value, json};

use super::{SubagentsInput, build_history};
use crate::providers::ProvidersView;

fn providers() -> ProvidersView {
    ProvidersView {
        voice: VoiceStatus::default(),
        state: crate::providers::fallback(),
        session_id: Some("s1".into()),
        pinned: Vec::new(),
        engine: None,
    }
}

fn event(seq: u64, kind: &str, payload: Value) -> SessionEvent {
    SessionEvent {
        session_id: "s1".into(),
        seq,
        kind: kind.into(),
        payload,
    }
}

fn user_msg(seq: u64, text: &str, ts: u64) -> SessionEvent {
    event(seq, "user_message", json!({ "content": text, "timestamp_ms": ts }))
}

fn assistant_msg(seq: u64, text: &str, ts: u64) -> SessionEvent {
    event(seq, "assistant_message", json!({ "content": text, "timestamp_ms": ts }))
}

fn tool_call(seq: u64, call_id: &str, name: &str, args: Value, ts: u64) -> SessionEvent {
    event(
        seq,
        "tool_call",
        json!({ "call_id": call_id, "name": name, "arguments": args, "timestamp_ms": ts }),
    )
}

fn tool_ok(seq: u64, call_id: &str, output: String, ts: u64) -> SessionEvent {
    event(
        seq,
        "tool_result",
        json!({ "call_id": call_id, "ok": true, "result": { "ok": true, "output": output }, "timestamp_ms": ts }),
    )
}

fn task_view(
    id: &str,
    title: &str,
    state: WorkState,
    rev: u64,
    finished: Option<u64>,
) -> TaskView {
    TaskView {
        task_id: id.into(),
        parent_session_id: "s1".into(),
        child_session_id: format!("child-{id}"),
        title: title.into(),
        work_state: state,
        provider_id: None,
        model: None,
        reasoning_effort: None,
        summary: (state == WorkState::ResultAvailable).then(|| format!("done {id}")),
        error: (state == WorkState::Failed).then(|| format!("err {id}")),
        started_at_ms: Some(1200),
        finished_at_ms: finished,
        created_seq: 1,
        revision: rev,
        context: TaskContext::default(),
    }
}

fn delegate_pair(
    call_seq: u64,
    call_id: &str,
    task: &TaskView,
    ts: u64,
) -> Vec<SessionEvent> {
    let output = json!({ "task": {
        "task_id": task.task_id,
        "parent_session_id": task.parent_session_id,
        "child_session_id": task.child_session_id,
        "title": task.title,
        "work_state": task.work_state,
        "started_at_ms": task.started_at_ms,
        "updated_seq": task.revision,
    }}).to_string();
    vec![
        tool_call(call_seq, call_id, "delegate_task", json!({ "prompt": task.title }), ts),
        tool_ok(call_seq + 1, call_id, output, ts + 10),
    ]
}

fn status_event(seq: u64, task: &TaskView, ts: u64) -> SessionEvent {
    let mut payload = serde_json::to_value(task).expect("task json");
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("timestamp_ms".into(), json!(ts));
    }
    event(seq, "delegated_task_updated", payload)
}

fn node_tag(node: &UiNode) -> String {
    match node {
        UiNode::Box { style, children, .. } => {
            if let Some(key) = &style.key {
                return key.clone();
            }
            if let [only] = children.as_slice() {
                return node_tag(only);
            }
            "box".into()
        }
        UiNode::Clickable { id, .. } => id.clone(),
        UiNode::Collapsible { id, .. } => id.clone(),
        _ => "other".into(),
    }
}

fn turn_tags(events: &[SessionEvent], tasks: &[TaskView], running: bool) -> Vec<String> {
    let history = build_history(
        events,
        &BTreeMap::new(),
        &providers(),
        SubagentsInput {
            tasks,
            expanded: &BTreeSet::new(),
            now_ms: 10_000,
        },
        running,
    );
    let Some(UiNode::Box { children, .. }) = history.nodes.last() else {
        panic!("expected assistant turn box, got {:?}", history.nodes);
    };
    children.iter().map(node_tag).collect()
}

fn collect_titles(node: &UiNode, out: &mut Vec<String>) {
    match node {
        UiNode::RichText { value, .. } => out.push(value.clone()),
        UiNode::Box { children, .. }
        | UiNode::Clickable { children, .. }
        | UiNode::Collapsible { children, .. } => {
            for child in children {
                collect_titles(child, out);
            }
        }
        _ => {}
    }
}

#[test]
fn live_turn_keeps_spawn_anchored_and_status_inline() {
    let a_start = task_view("task-a", "Investigate logs", WorkState::Working, 1, None);
    let a_done = task_view("task-a", "Investigate logs", WorkState::ResultAvailable, 2, Some(2500));
    let mut events = vec![
        user_msg(1, "go", 1000),
        tool_call(2, "c1", "read_file", json!({ "path": "a.rs" }), 1100),
        tool_ok(3, "c1", "ok".into(), 1150),
    ];
    events.extend(delegate_pair(4, "c2", &a_start, 1300));
    events.push(status_event(6, &a_start, 1310));
    events.push(assistant_msg(7, "Spawned A, continuing", 1500));
    events.push(tool_call(8, "c3", "run_command", json!({ "command": "ls" }), 1600));
    events.push(tool_ok(9, "c3", "ok".into(), 1650));
    events.push(status_event(10, &a_done, 2500));
    events.push(tool_call(11, "c4", "edit_file", json!({ "path": "b.rs" }), 2600));

    let tags = turn_tags(&events, &[a_done], true);
    assert_eq!(
        tags,
        vec![
            "tool-run-2",
            "subagents-group-s1-4-card",
            "reply-7",
            "tool-run-8",
            "subagent-status-task-a-10",
            "tool-run-11",
        ]
    );
}

#[test]
fn settled_turn_keeps_spawns_and_status_outside_collapsed_work() {
    let a_start = task_view("task-a", "Investigate logs", WorkState::Working, 1, None);
    let a_done = task_view("task-a", "Investigate logs", WorkState::ResultAvailable, 2, Some(2500));
    let mut events = vec![
        user_msg(1, "go", 1000),
        tool_call(2, "c1", "read_file", json!({ "path": "a.rs" }), 1100),
        tool_ok(3, "c1", "ok".into(), 1150),
    ];
    events.extend(delegate_pair(4, "c2", &a_start, 1300));
    events.push(status_event(6, &a_start, 1310));
    events.push(tool_call(7, "c3", "run_command", json!({ "command": "ls" }), 1600));
    events.push(tool_ok(8, "c3", "ok".into(), 1650));
    events.push(status_event(9, &a_done, 2500));
    events.push(assistant_msg(10, "All done", 3000));

    let tags = turn_tags(&events, &[a_done], false);
    assert_eq!(
        tags,
        vec![
            "turn-work-s1-1",
            "subagents-group-s1-4-card",
            "turn-work-s1-1-1",
            "subagent-status-task-a-9",
            "reply-10",
        ]
    );
}

#[test]
fn settled_turn_without_spawns_uses_single_collapsible() {
    let events = vec![
        user_msg(1, "go", 1000),
        tool_call(2, "c1", "read_file", json!({ "path": "a.rs" }), 1100),
        tool_ok(3, "c1", "ok".into(), 1200),
        assistant_msg(4, "Done", 2000),
    ];
    let tags = turn_tags(&events, &[], false);
    assert_eq!(tags, vec!["turn-work-s1-1", "reply-4"]);
}

#[test]
fn parallel_burst_groups_while_separated_bursts_split() {
    let a = task_view("task-a", "A", WorkState::Working, 1, None);
    let b = task_view("task-b", "B", WorkState::Working, 1, None);
    let c = task_view("task-c", "C", WorkState::Working, 1, None);
    let mut events = vec![
        user_msg(1, "go", 1000),
        tool_call(2, "cap", "orchestrator_capabilities", json!({}), 1100),
        tool_ok(3, "cap", "{}".into(), 1110),
    ];
    events.extend(delegate_pair(4, "c1", &a, 1200));
    events.push(status_event(6, &a, 1205));
    events.push(event(
        7,
        "tool_call",
        json!({
            "call_id": "ext-wrap",
            "name": "call_mcp_tool",
            "source": "external",
            "arguments": { "ServerName": "nacho", "ToolName": "delegate_task" },
            "timestamp_ms": 1210,
        }),
    ));
    events.extend(delegate_pair(8, "c2", &b, 1220));
    events.push(status_event(10, &b, 1225));
    events.push(assistant_msg(11, "First wave started", 1500));
    events.extend(delegate_pair(12, "c3", &c, 2000));
    events.push(status_event(14, &c, 2005));

    let tags = turn_tags(&events, &[a, b, c], true);
    assert_eq!(
        tags,
        vec![
            "subagents-group-s1-4-card",
            "reply-11",
            "subagents-group-s1-12-card",
        ]
    );
}

#[test]
fn status_transitions_render_inline_without_duplicating_spawn() {
    let working = task_view("task-a", "Worker", WorkState::Working, 1, None);
    let waiting = task_view("task-a", "Worker", WorkState::WaitingForChildren, 2, None);
    let waiting_dup = task_view("task-a", "Worker", WorkState::WaitingForChildren, 3, None);
    let resumed = task_view("task-a", "Worker", WorkState::Working, 4, None);
    let failed = task_view("task-a", "Worker", WorkState::Failed, 5, Some(5000));
    let mut events = vec![user_msg(1, "go", 1000)];
    events.extend(delegate_pair(2, "c1", &working, 1200));
    events.push(status_event(4, &working, 1205));
    events.push(status_event(5, &waiting, 2000));
    events.push(status_event(6, &waiting_dup, 2100));
    events.push(status_event(7, &resumed, 3000));
    events.push(status_event(8, &failed, 5000));

    let history = build_history(
        &events,
        &BTreeMap::new(),
        &providers(),
        SubagentsInput {
            tasks: &[failed],
            expanded: &BTreeSet::new(),
            now_ms: 10_000,
        },
        true,
    );
    let Some(UiNode::Box { children, .. }) = history.nodes.last() else {
        panic!("expected turn box");
    };
    let tags: Vec<_> = children.iter().map(node_tag).collect();
    assert_eq!(
        tags,
        vec![
            "subagents-group-s1-2-card",
            "subagent-status-task-a-5",
            "subagent-status-task-a-7",
            "subagent-status-task-a-8",
        ]
    );
    let mut texts = Vec::new();
    for child in &children[1..] {
        collect_titles(child, &mut texts);
    }
    assert!(texts.iter().any(|t| t.starts_with("Subagent waiting")));
    assert!(texts.iter().any(|t| t.starts_with("Subagent resumed")));
    assert!(texts.iter().any(|t| t.starts_with("Subagent failed")));
}

#[test]
fn post_reply_status_update_appears_after_final_reply() {
    let a_start = task_view("task-a", "Background", WorkState::Working, 1, None);
    let a_done = task_view("task-a", "Background", WorkState::ResultAvailable, 2, Some(4000));
    let mut events = vec![user_msg(1, "go", 1000)];
    events.extend(delegate_pair(2, "c1", &a_start, 1200));
    events.push(status_event(4, &a_start, 1205));
    events.push(assistant_msg(5, "Kicked off background task.", 1500));
    events.push(status_event(6, &a_done, 4000));

    let tags = turn_tags(&events, &[a_done], false);
    assert_eq!(
        tags,
        vec![
            "subagents-group-s1-2-card",
            "reply-5",
            "subagent-status-task-a-6",
        ]
    );
}
