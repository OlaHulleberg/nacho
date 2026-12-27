#![allow(clippy::unwrap_used)]

mod native;

use serde_json::json;

use super::{FakeHost, SessionEvent, action, render, tool_event};

fn append(host: &FakeHost, id: &str, seq: u64) {
    let payload = json!({"content":format!("history-{id}-{seq}-end")});
    host.events
        .lock()
        .unwrap()
        .entry(id.into())
        .or_default()
        .push(SessionEvent {
            session_id: id.into(),
            ..tool_event(seq, "user_message", payload)
        });
}

#[test]
fn oversized_pages_shrink_without_skipping_or_duplicating_events() {
    let _guard = super::RENDER_LOCK.lock().unwrap();
    let host = FakeHost::default();
    host.seed_studio(json!({"selected_session_id":"large"}));
    for i in 1..=1005 {
        append(&host, "large", i);
    }
    *host.history_fault.lock().unwrap() = Some(4);
    let tree = render(&host);
    for i in [1, 4, 5, 1000, 1005] {
        assert!(tree.contains(&format!("history-large-{i}-end")));
    }
    let requests = host.page_requests.lock().unwrap();
    assert!(requests.iter().all(|(_, limit)| limit.is_some()));
    assert_eq!(requests.last(), Some(&(1004, Some(4))));
    assert!(!tree.contains("retry_history"));
}

#[test]
fn bad_refresh_keeps_last_good_history_and_can_retry_without_sending_a_turn() {
    let _guard = super::RENDER_LOCK.lock().unwrap();
    let host = FakeHost::default();
    host.seed_studio(json!({"selected_session_id":"stale"}));
    append(&host, "stale", 1);
    assert!(render(&host).contains("history-stale-1-end"));
    append(&host, "stale", 2);
    *host.history_fault.lock().unwrap() = Some(0);
    let failed = render(&host);
    assert!(failed.contains("history-stale-1-end"));
    assert!(failed.contains("retry_history"));
    assert!(!failed.contains("history-stale-2-end"));
    host.seed_studio(json!({"selected_session_id":"other"}));
    append(&host, "other", 1);
    let other = render(&host);
    assert!(other.contains("retry_history"));
    assert!(!other.contains("history-stale"));
    host.seed_studio(json!({"selected_session_id":"stale"}));
    *host.history_fault.lock().unwrap() = None;
    assert!(action(&host, "retry_history", json!({})).ok);
    assert!(host.runtime_turns.lock().unwrap().is_empty());
    let recovered = render(&host);
    assert!(!recovered.contains("retry_history"));
    assert!(recovered.contains("history-stale-2-end"));
}

#[test]
fn narrow_headers_keep_navigation_and_history_retry_together() {
    let _guard = super::RENDER_LOCK.lock().unwrap();
    let host = FakeHost::default();
    host.seed_studio(json!({"selected_session_id":"unavailable"}));
    append(&host, "unavailable", 1);
    *host.history_fault.lock().unwrap() = Some(0);
    for viewport in ["compact", "medium"] {
        let input = json!({"client_context":{"viewport":viewport}});
        let surface = super::block_on(super::api::dispatch(
            &host,
            super::SERVICE,
            "render_ui",
            input,
        ))
        .unwrap()
        .to_string();
        assert!(surface.contains("conv-menu"));
        assert!(surface.contains("retry_history"));
    }
    assert!(host.runtime_turns.lock().unwrap().is_empty());
}

fn image_request(value: &serde_json::Value) -> Option<&serde_json::Value> {
    if value["history_image"].is_u64() {
        return Some(value);
    }
    match value {
        serde_json::Value::Object(map) => map.values().find_map(image_request),
        serde_json::Value::Array(items) => items.iter().find_map(image_request),
        _ => None,
    }
}

fn seed_images(host: &FakeHost, data: &str) {
    host.seed_studio(json!({"selected_session_id":"sess-tools"}));
    let mut pair = Vec::new();
    for i in 0..8 {
        let call = json!({"call_id":format!("read-{i}"),"name":"read_file","arguments":{"path":"shot.png"}});
        let image = json!({
            "id":format!("file-{i}"),"name":"shot.png","mime_type":"image/png",
            "size_bytes":data.len()/4*3,"data_base64":data,
        });
        let result = json!({"call_id":call["call_id"],"ok":true,"result":{"images":[image]}});
        pair.push(tool_event(2 * i + 1, "tool_call", call));
        pair.push(tool_event(2 * i + 2, "tool_result", result));
    }
    host.events
        .lock()
        .unwrap()
        .insert("sess-tools".into(), pair);
}

#[test]
fn image_heavy_history_uses_small_previews_and_only_reads_the_delta() {
    let _guard = super::RENDER_LOCK.lock().unwrap();
    let host = FakeHost::default();
    let data = "ABCD".repeat(256 * 1024);
    seed_images(&host, &data);
    let tree = render(&host);
    assert_eq!(tree.matches("history_image").count(), 8);
    assert!(!tree.contains(&data[..64]));
    assert!(tree.len() < 128 * 1024);
    println!(
        "{} bytes of encoded images, {} bytes in the entire UI",
        data.len() * 8,
        tree.len()
    );
    host.page_requests.lock().unwrap().clear();
    append(&host, "sess-tools", 17);
    let updated = render(&host);
    println!("UI after append: {} bytes", updated.len());
    assert!(updated.contains("history-sess-tools-17-end"));
    assert_eq!(updated.matches("history_image").count(), 8);
    assert_eq!(*host.page_requests.lock().unwrap(), [(16, Some(16))]);
    host.page_requests.lock().unwrap().clear();
    render(&host);
    assert!(host.page_requests.lock().unwrap().is_empty());
    let value = serde_json::from_str(&updated).unwrap();
    let mut payload = image_request(&value).unwrap().clone();
    let seq = payload["history_image"].as_u64().unwrap();
    let result = action(&host, "download_file", payload.clone());
    assert!(result.ok);
    assert_eq!(
        result.data["download"]["bytes_base64"].as_str(),
        Some(data.as_str())
    );
    assert_eq!(*host.page_requests.lock().unwrap(), [(seq - 1, Some(1))]);
    host.seed_studio(json!({"selected_session_id":"elsewhere"}));
    assert!(!action(&host, "download_file", payload.clone()).ok);
    host.seed_studio(json!({"selected_session_id":"sess-tools"}));
    payload["id"] = json!("wrong-file");
    assert!(!action(&host, "download_file", payload).ok);
}

#[test]
fn new_uploads_restore_without_duplicate_images_or_reloading_history() {
    let _guard = super::RENDER_LOCK.lock().unwrap();
    let host = FakeHost::default();
    host.seed_studio(json!({"selected_session_id":"uploads"}));
    for seq in 1..=3 {
        let payload = json!({
            "content":format!("message-{seq}"),
            "attachments":[{
                "id":format!("upload-{seq}"), "name":"upload.png",
                "mime_type":"image/png", "size_bytes":4
            }]
        });
        host.events
            .lock()
            .unwrap()
            .entry("uploads".into())
            .or_default()
            .push(SessionEvent {
                session_id: "uploads".into(),
                ..tool_event(seq, "user_message", payload)
            });
        host.page_requests.lock().unwrap().clear();
        let tree = render(&host);
        assert_eq!(tree.matches("YWJjZA==").count(), seq as usize);
        assert_eq!(*host.page_requests.lock().unwrap(), [(seq - 1, Some(16))]);
    }
}

fn assert_window(tree: &str, present: &[u64], absent: &[u64], has_older: bool) {
    for seq in present {
        assert!(tree.contains(&format!("history-long-thread-{seq}-end")));
    }
    for seq in absent {
        assert!(!tree.contains(&format!("history-long-thread-{seq}-end")));
    }
    assert_eq!(tree.contains("load_older_history"), has_older);
    assert_eq!(tree.contains("history-loading-before-"), has_older);
    assert!(tree.contains("user-turn-300"));
}

#[test]
fn tail_window_loads_latest_events_and_prepends_older_on_scroll() {
    let _guard = super::RENDER_LOCK.lock().unwrap();
    let host = FakeHost::default();
    *host.tail_paging.lock().unwrap() = true;
    host.seed_studio(json!({"selected_session_id":"long-thread"}));
    for i in 1..=300 {
        append(&host, "long-thread", i);
    }
    assert_window(&render(&host), &[173, 300], &[1], true);
    assert_eq!(host.page_requests.lock().unwrap().len(), 1);
    let step = action(
        &host,
        "load_older_history",
        json!({"session_id": "long-thread", "before_seq": 173}),
    );
    assert_eq!((step.ok, &step.data["earliest_seq"]), (true, &json!(45)));
    assert_window(&render(&host), &[45, 300], &[1], true);
    let last = action(
        &host,
        "load_older_history",
        json!({"session_id": "long-thread", "before_seq": 45}),
    );
    assert_eq!((last.ok, &last.data["earliest_seq"]), (true, &json!(1)));
    assert_window(&render(&host), &[1, 300], &[], false);
}

#[test]
fn tool_heavy_tail_loads_past_folded_tools_to_deliver_visible_messages() {
    let _guard = super::RENDER_LOCK.lock().unwrap();
    let host = FakeHost::default();
    *host.tail_paging.lock().unwrap() = true;
    host.seed_studio(json!({"selected_session_id":"tool-heavy"}));
    for i in 1..=20 {
        append(&host, "tool-heavy", i);
    }
    let mut seq = 21u64;
    for i in 0..80 {
        let call = json!({"call_id":format!("c-{i}"),"name":"read_file","arguments":{"path":"a.rs"}});
        let res = json!({"call_id":format!("c-{i}"),"ok":true,"result":{"output":"ok"}});
        host.events
            .lock()
            .unwrap()
            .entry("tool-heavy".into())
            .or_default()
            .push(SessionEvent {
                session_id: "tool-heavy".into(),
                ..tool_event(seq, "tool_call", call)
            });
        seq += 1;
        host.events
            .lock()
            .unwrap()
            .entry("tool-heavy".into())
            .or_default()
            .push(SessionEvent {
                session_id: "tool-heavy".into(),
                ..tool_event(seq, "tool_result", res)
            });
        seq += 1;
    }
    let tree = render(&host);
    assert!(tree.contains("history-tool-heavy-11-end"));
    assert!(tree.contains("history-tool-heavy-20-end"));
}

#[test]
fn compaction_dividers_stay_visible_between_segments_and_after_replay() {
    let _guard = super::RENDER_LOCK.lock().unwrap();
    let host = FakeHost::default();
    let id = "history-compaction";
    host.seed_studio(json!({"selected_session_id":id}));
    let event = |seq, kind, payload| SessionEvent {
        session_id: id.into(),
        ..tool_event(seq, kind, payload)
    };
    host.events.lock().unwrap().insert(id.into(), vec![
        event(1, "user_message", json!({"content":"Start here"})),
        event(2, "assistant_message", json!({"content":"Before boundary"})),
        event(3, "compacted", json!({"timestamp_ms":1234,"summary":"do not render"})),
        event(4, "reasoning_summary", json!({"content":"planning"})),
        event(5, "assistant_message", json!({"content":"After boundary"})),
        event(6, "compaction_failed", json!({})),
        event(7, "compaction_cancelled", json!({})),
        event(8, "compacted", json!({"messages_before":45,"messages_after":8})),
    ]);
    for running in [true, false] {
        *host.running.lock().unwrap() = running;
        let tree = render(&host);
        let (before, rest) = tree.split_once("Context compacted").unwrap();
        assert!(before.contains("Before boundary"));
        assert!(!before.contains("turn-work-"));
        assert!(rest.contains("After boundary"));
        assert!(rest.contains("Context compaction failed"));
        assert!(rest.contains("Context compaction cancelled"));
        assert_eq!(rest.matches("Context compacted").count(), 1);
        assert!(!tree.contains("do not render"));
    }
}

#[test]
fn empty_remote_window_renders_spinner_then_retry_instead_of_composer() {
    let _guard = super::RENDER_LOCK.lock().unwrap();
    let host = FakeHost::default();
    host.seed_studio(json!({"selected_session_id":"loading"}));
    let seed = |head, phase| {
        host.store.lock().unwrap().insert(
            ("session_event_sync".into(), "loading".into()),
            json!({"session_id":"loading","head_seq":head,"phase":phase}),
        );
    };
    seed(51, "ready");
    let loading = render(&host);
    assert!(loading.contains("Loading thread…") && loading.contains("conversation-loading"));
    assert!(!loading.contains("New Thread") && !loading.contains("send_prompt"));
    seed(51, "failed");
    let failed = render(&host);
    assert!(failed.contains("retry_history") && !failed.contains("Loading thread…"));
    seed(0, "ready");
    let empty = render(&host);
    assert!(empty.contains("send_prompt") && !empty.contains("conversation-loading"));
}

#[test]
fn cold_floor_is_bounded_and_only_remote_boundary_hydrates() {
    let _guard = super::RENDER_LOCK.lock().unwrap();
    let host = FakeHost::default();
    *host.tail_paging.lock().unwrap() = true;
    host.seed_studio(json!({"selected_session_id":"cold-window"}));
    for i in 1..=500 {
        append(&host, "cold-window", i);
    }
    host.store.lock().unwrap().insert(
        ("ui_conv_history_floor".into(), "cold-window".into()),
        json!(1),
    );
    let tree = render(&host);
    assert!(
        tree.contains("history-cold-window-500-end") && !tree.contains("history-cold-window-1-end")
    );
    assert_eq!(host.page_requests.lock().unwrap().len(), 1);
    let step = |before| {
        action(
            &host,
            "load_older_history",
            json!({"session_id":"cold-window","before_seq":before}),
        )
    };
    let calls = || {
        host.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.ends_with(".hydrate_before"))
            .count()
    };
    assert!(step(373).ok);
    assert_eq!(calls(), 0);
    host.store.lock().unwrap().insert(
        ("session_event_sync".into(), "cold-window".into()),
        json!({"session_id":"cold-window","head_seq":500,"floor_seq":245}),
    );
    assert!(step(245).ok);
    assert_eq!(calls(), 1);
}
