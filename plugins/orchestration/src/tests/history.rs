use super::*;

fn history(count: usize, content: &str) -> FakeHost {
    let host = FakeHost::with_executor();
    for _ in 0..count {
        host.append_event(
            json!({"session_id":"t","kind":"assistant_message","payload":{"content":content}}),
        );
    }
    host
}

fn page(host: &FakeHost, mut args: Value) -> Value {
    args["thread_id"] = json!("t");
    invoke(host, "root", "read_thread", args)
}

#[test]
fn tail_and_exclusive_cursors_page_in_ascending_order() {
    let host = history(510, "hi");
    let tail = page(&host, json!({}));
    assert_eq!(tail["page"]["returned"], 20);
    assert_eq!(tail["events"][0]["seq"], 491);
    assert_eq!(tail["events"][19]["seq"], 510);
    assert_eq!(tail["page"]["has_newer"], false);
    assert_eq!(tail["page"]["next_before_seq"], 491);
    let older = page(&host, json!({"before_seq":491}));
    assert_eq!(older["page"]["next_before_seq"], 471);
    assert_eq!(older["page"]["next_after_seq"], 490);
    assert_eq!(older["page"]["has_older"], true);
    let start = page(&host, json!({"after_seq":0}));
    assert_eq!(start["events"][0]["seq"], 1);
    assert_eq!(start["page"]["next_after_seq"], 20);
    assert_eq!(start["page"]["has_older"], false);
    let last = page(&host, json!({"after_seq":490}));
    assert_eq!(last["events"], tail["events"]);
    assert_eq!(last["page"]["has_newer"], false);
}

#[test]
fn storage_byte_cutoff_preserves_both_page_cursors() {
    let mut host = history(4, "large");
    host.event_page_cap = Some(2);
    assert_eq!(page(&host, json!({}))["page"]["next_before_seq"], 3);
    assert_eq!(
        page(&host, json!({"after_seq":0}))["page"]["next_after_seq"],
        2
    );
}

#[test]
fn large_limit_fetches_one_extra_for_lookahead() {
    let host = history(510, "hi");
    let many = page(&host, json!({"limit":999,"full":true}));
    assert_eq!(many["page"]["returned"], 500);
    assert_eq!(
        host.get_events_requests.lock().unwrap().last().unwrap()["limit"],
        501
    );
}

#[test]
fn only_payload_values_are_shortened_by_kind() {
    let host = history(0, "");
    let body = format!("start{}end", "中".repeat(5000));
    host.append_event(json!({"session_id":"t","kind":"user_message","payload":{
        "content":body,"args":[{"output":body}]
    }}));
    let read = page(&host, json!({}));
    let payload = &read["events"][0]["payload"];
    let content = payload["content"].as_str().unwrap();
    assert!(content.starts_with("start") && content.ends_with("end"));
    assert!(content.contains("truncated 1008 of 5008 chars"));
    assert!(
        payload["args"][0]["output"]
            .as_str()
            .unwrap()
            .contains("truncated 3508")
    );
    assert_eq!(read["page"]["truncated_strings"], 2);
    assert_eq!(read["page"]["omitted_chars"], 4516);
    let short = page(&host, json!({"max_chars":3}));
    assert_eq!(short["events"][0]["kind"], "user_message");
    assert!(
        short["events"][0]["payload"]["content"]
            .as_str()
            .unwrap()
            .ends_with('d')
    );
}

#[test]
fn byte_budget_keeps_nearest_anchor_and_can_be_disabled_independently() {
    let host = history(20, &"x".repeat(6000));
    let read = page(&host, json!({}));
    assert_eq!(read["page"]["budget_bytes"], 51200);
    let bytes = serde_json::to_vec(&read["events"]).unwrap().len();
    assert!(bytes <= 51200);
    assert_eq!(read["page"]["bytes"], bytes);
    assert_eq!(
        read["events"].as_array().unwrap().last().unwrap()["seq"],
        20
    );
    assert!(read["page"]["omitted_events"].as_u64().unwrap() > 0);
    let forward = page(&host, json!({"after_seq":2,"max_bytes":1}));
    assert_eq!(forward["page"]["returned"], 1);
    assert_eq!(forward["page"]["next_after_seq"], 3);
    let older = page(&host, json!({"before_seq":10,"max_bytes":1}));
    assert_eq!(older["page"]["next_before_seq"], 9);
    let unlimited = page(&host, json!({"max_chars":0,"max_bytes":0}));
    assert_eq!(unlimited["page"]["returned"], 20);
    assert_eq!(unlimited["page"]["truncated"], false);
    assert_eq!(
        unlimited,
        page(&host, json!({"full":true,"max_bytes":1,"max_chars":1}))
    );
    let capped = page(&host, json!({"max_bytes":0}));
    assert_eq!(capped["page"]["truncated_strings"], 20);
    assert_eq!(
        page(&host, json!({"max_chars":0}))["page"]["truncated_strings"],
        0
    );
}

#[test]
fn task_and_wait_caps_leave_the_original_result_available() {
    let host = FakeHost::with_executor();
    host.running_sessions.lock().unwrap().push("parent".into());
    let body = "a".repeat(9000);
    let delegated = invoke(&host, "parent", "delegate_task", json!({"task":body}));
    flush(&host);
    let task = &delegated["task"];
    for full in [false, true] {
        let wait = invoke(
            &host,
            "parent",
            "wait_thread",
            json!({"thread_id":task["child_session_id"],"full":full}),
        );
        let status = invoke(
            &host,
            "parent",
            "task_status",
            json!({"task_id":task["task_id"],"full":full}),
        );
        assert_eq!(status["task"]["summary"], wait["summary"]);
        assert_eq!(status["summary_truncated"], wait["summary_truncated"]);
        if full {
            assert_eq!(wait["summary"], format!("Handled: {body}"));
            assert!(wait.get("summary_truncated").is_none());
        } else {
            assert_eq!(wait["summary_truncated"], true);
            assert!(
                wait["summary"]
                    .as_str()
                    .unwrap()
                    .contains("truncated 1009 of 9009 chars")
            );
        }
    }
}
