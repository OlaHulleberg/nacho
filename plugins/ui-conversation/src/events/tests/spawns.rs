use super::*;

const AGENTS: &str = "subagents-group-thread-3";
const THREADS: &str = "launched-threads-group-thread-5";

fn start() -> Vec<SessionEvent> {
    vec![
        event(
            1,
            "user_message",
            json!({"content":"Start","timestamp_ms":1000}),
        ),
        event(2, "reasoning_summary", json!({"content":"Planning"})),
    ]
}

fn delegate() -> [SessionEvent; 2] {
    let task = json!({"task":{"task_id":"t","child_session_id":"child","title":"Review","work_state":"working"}});
    [
        event(
            3,
            "tool_call",
            json!({"name":"delegate_task","call_id":"d"}),
        ),
        event(
            4,
            "tool_result",
            json!({"call_id":"d","result":{"ok":true,"output":task.to_string()}}),
        ),
    ]
}

fn launch(seq: u64, id: &str, started: bool) -> [SessionEvent; 2] {
    let output = json!({"session":{"id":id,"title":"New thread"},"started":started});
    [
        event(
            seq,
            "tool_call",
            json!({"name":"launch_thread","call_id":id,
            "arguments":{"provider_id":"acp_codex","model":"small"}}),
        ),
        event(
            seq + 1,
            "tool_result",
            json!({"call_id":id,"result":{"ok":true,"output":output.to_string()}}),
        ),
    ]
}

fn items(events: &[SessionEvent], running: bool, open: &[&str]) -> Value {
    let expanded = open.iter().map(|key| key.to_string()).collect();
    let view = render_expanded(events, running, &expanded);
    let mut history: Value = serde_json::from_str(&view).unwrap();
    history[1]["children"].take()
}

fn settled(mut events: Vec<SessionEvent>, open: &[&str]) -> Value {
    events.push(event(
        9,
        "assistant_message",
        json!({"content":"Ready","timestamp_ms":3000}),
    ));
    let rows = items(&events, false, open);
    assert_eq!(rows[0]["title"], "Worked for 2s");
    assert!(!rows[0].to_string().contains("-group-thread-"));
    assert_eq!(
        rows.as_array().unwrap().last().unwrap()["style"]["key"],
        "reply-9"
    );
    rows
}

#[test]
fn delegated_card_sits_between_work_and_reply() {
    let mut events = start();
    events.extend(delegate());
    let rows = settled(events, &[AGENTS]);
    assert_eq!(rows[1]["children"][0]["id"], AGENTS);
    let row = &rows[1]["children"][1]["children"][0];
    assert_eq!(row["action_id"], "select_session");
    assert_eq!(row["payload"]["session_id"], "child");
    let tile = &rows[1]["children"][0]["children"][0]["children"][0]["children"][0];
    assert_eq!(tile["children"][0]["size"], 13);
    assert!(tile["style"]["z_index"].is_null());
    let badge = &row["children"][0]["children"];
    assert_eq!(badge[0]["children"][0]["size"], 14);
    assert_eq!(badge[1]["style"]["width"], 8);
    assert!(badge[1]["style"]["z_index"].is_null());
    assert_eq!(rows.as_array().unwrap().len(), 3);
}

#[test]
fn live_and_replyless_spawns_stay_out_of_the_handoff() {
    let mut events = start();
    events.extend(delegate());
    events.extend(launch(5, "peer", false));
    for running in [true, false] {
        let rows = items(&events, running, &[]);
        assert_eq!(rows[0].to_string().contains("label_handoff"), running);
        for (index, key) in [(1, AGENTS), (2, THREADS)] {
            assert_eq!(rows[index]["children"][0]["id"], key);
            assert!(!rows[index].to_string().contains("label_handoff"));
        }
    }
}

#[test]
fn unresolved_and_failed_spawns_remain_tool_steps() {
    for name in ["launch_thread", "delegate_task"] {
        let mut events = start();
        events.push(event(
            3,
            "tool_call",
            json!({"name":name,"call_id":"pending"}),
        ));
        events.push(event(
            4,
            "tool_call",
            json!({"name":name,"call_id":"failed"}),
        ));
        events.push(event(
            5,
            "tool_result",
            json!({"call_id":"failed","result":{"ok":false}}),
        ));
        let rows = settled(events, &[]);
        assert_eq!(rows.as_array().unwrap().len(), 2);
        for id in ["tool-pending", "tool-failed"] {
            assert!(rows[0].to_string().contains(id));
        }
    }
}

#[test]
fn thread_card_shows_launch_facts_and_links_once() {
    let mut events = start();
    events.extend(launch(5, "peer", true));
    events.extend(launch(7, "draft", false));
    let rows = settled(events, &[THREADS]);
    let children = &rows[1]["children"];
    assert_eq!(children[0]["id"], THREADS);
    assert_eq!(
        children[0]["children"][0]["children"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(children[0]["children"][1]["label"], "2 threads");
    for (index, id, status) in [(1, "peer", "Started"), (2, "draft", "Created")] {
        let row = &children[index];
        assert_eq!(row["service"], "service.ui.shell");
        assert_eq!(row["action_id"], "select_session");
        assert_eq!(row["payload"]["session_id"], id);
        assert_eq!(row["children"][0]["children"][0]["name"], "mock-codex-logo");
        assert_eq!(
            row["children"][1]["children"][1]["value"],
            format!("{status} · acp_codex · small")
        );
        assert_eq!(row["children"][2]["name"], "arrow-up-right");
    }
    let view = rows.to_string();
    assert_eq!(view.matches("select_session").count(), 2);
    assert!(!view.contains("Open ") && !view.contains("tool-run-"));
}

#[test]
fn mixed_spawns_toggle_independently() {
    let mut events = start();
    events.extend(delegate());
    events.extend(launch(5, "peer", true));
    for open in [THREADS, AGENTS] {
        let rows = settled(events.clone(), &[open]);
        for (index, key) in [(1, AGENTS), (2, THREADS)] {
            let header = &rows[index]["children"][0];
            assert_eq!(header["action_id"], "toggle_subagents_group");
            assert_eq!(header["payload"]["key"], key);
            assert_eq!(
                rows[index].to_string().contains("select_session"),
                key == open
            );
        }
    }
}

#[test]
fn thread_logos_follow_each_launch_in_both_disclosure_states() {
    let mut events = start();
    events.extend(launch(5, "peer", true));
    let mut draft = launch(7, "draft", false);
    draft[0].payload["arguments"] = json!({});
    events.extend(draft);
    for open in [false, true] {
        let rows = settled(events.clone(), if open { &[THREADS] } else { &[] });
        let card = &rows[1]["children"];
        assert_eq!(card.as_array().unwrap().len(), if open { 3 } else { 1 });
        let tiles = &card[0]["children"][0]["children"];
        for (index, icon) in ["mock-codex-logo", "message-square-plus"]
            .iter()
            .enumerate()
        {
            assert_eq!(tiles[index]["children"][0]["name"], *icon);
            assert!(tiles[index]["style"]["z_index"].is_null());
            if open {
                let badge = &card[index + 1]["children"][0];
                assert!(badge["style"]["z_index"].is_null());
                assert_eq!(badge["children"][0]["name"], *icon);
                assert_eq!(badge["children"][0]["size"], 14);
            }
        }
        if open {
            assert_eq!(card[2]["children"][1]["children"][1]["value"], "Created");
        }
    }
}

#[test]
fn reversed_task_views_do_not_reorder_spawns() {
    let mut events = start();
    let mut views = Vec::new();
    for (seq, id) in [(3, "z"), (7, "a")] {
        let task = json!({"task_id":id,"parent_session_id":"thread","child_session_id":id,
            "title":id,"work_state":"working","created_seq":seq});
        events.push(event(
            seq,
            "tool_call",
            json!({"name":"delegate_task","call_id":id}),
        ));
        events.push(event(
            seq + 1,
            "tool_result",
            json!({"call_id":id,"result":{"ok":true,
            "output":json!({"task":task}).to_string()}}),
        ));
        events.extend(launch(seq + 2, &format!("launch-{id}"), true));
        views.push(serde_json::from_value(task).unwrap());
    }
    views.reverse();
    let tools = collect_tools(&events);
    let plan = subagents::GroupPlan::build(&events, &views, &tools, &BTreeSet::new());
    let tasks = &plan.groups[&3].tasks;
    assert_eq!(tasks, &[views[1].clone(), views[0].clone()]);
    assert_eq!(
        plan.launches[&5].iter().map(|l| l.seq).collect::<Vec<_>>(),
        [5, 9]
    );
}
