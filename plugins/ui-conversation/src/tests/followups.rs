#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;

use nacho_contracts::agent::{FollowUpDelivery, FollowUpItem, FollowUpListRes, FollowUpMode};
use nacho_contracts::ui::{DropdownItem, UiNode};
use serde_json::json;

use super::{FakeHost, action};
use crate::chat::followups::tray;
use crate::pending::followups::PendingState;

fn item(id: &str, mode: FollowUpMode, delivery: FollowUpDelivery, content: &str) -> FollowUpItem {
    FollowUpItem {
        id: id.to_owned(),
        mode,
        delivery,
        content: content.to_owned(),
        images: Vec::new(),
        audio: Vec::new(),
        attachments: Vec::new(),
    }
}

fn collect_text(node: &UiNode, out: &mut Vec<String>) {
    match node {
        UiNode::RichText { value, .. } | UiNode::Text { value, .. } => out.push(value.clone()),
        UiNode::Box { children, .. }
        | UiNode::Scroll { children, .. }
        | UiNode::Row { children, .. }
        | UiNode::Column { children, .. } => {
            for child in children {
                collect_text(child, out);
            }
        }
        UiNode::ActionButton {
            label: Some(label), ..
        } => out.push(label.clone()),
        UiNode::Dropdown { label, .. } => out.push(label.clone()),
        _ => {}
    }
}

fn collect_dropdowns<'a>(node: &'a UiNode, out: &mut Vec<(&'a str, &'a [DropdownItem])>) {
    match node {
        UiNode::Dropdown { label, items, .. } => out.push((label.as_str(), items.as_slice())),
        UiNode::Box { children, .. }
        | UiNode::Scroll { children, .. }
        | UiNode::Row { children, .. }
        | UiNode::Column { children, .. } => {
            for child in children {
                collect_dropdowns(child, out);
            }
        }
        _ => {}
    }
}

fn has_spinner(node: &UiNode) -> bool {
    match node {
        UiNode::Spinner { .. } => true,
        UiNode::Box { children, .. }
        | UiNode::Scroll { children, .. }
        | UiNode::Row { children, .. }
        | UiNode::Column { children, .. } => children.iter().any(has_spinner),
        _ => false,
    }
}

#[test]
fn tray_header_visibility_rules() {
    let single = FollowUpListRes {
        rev: 0,
        session_id: "s1".to_owned(),
        items: vec![item("a", FollowUpMode::Queue, FollowUpDelivery::Waiting, "one")],
        paused: false,
    };
    let mut texts = Vec::new();
    collect_text(&tray("s1", single, PendingState::default(), true).unwrap(), &mut texts);
    assert!(!texts.iter().any(|t| t == "Up next" || t == "Paused"));

    let single_paused = FollowUpListRes {
        rev: 0,
        session_id: "s1".to_owned(),
        items: vec![item("a", FollowUpMode::Queue, FollowUpDelivery::Waiting, "one")],
        paused: true,
    };
    let mut paused_texts = Vec::new();
    collect_text(
        &tray("s1", single_paused, PendingState::default(), true).unwrap(),
        &mut paused_texts,
    );
    assert!(paused_texts.iter().any(|t| t == "Paused"));
    assert!(paused_texts.iter().any(|t| t == "Resume"));

    let two = FollowUpListRes {
        rev: 0,
        session_id: "s1".to_owned(),
        items: vec![
            item("a", FollowUpMode::Queue, FollowUpDelivery::Waiting, "one"),
            item("b", FollowUpMode::Hold, FollowUpDelivery::Waiting, "two"),
        ],
        paused: false,
    };
    let mut two_texts = Vec::new();
    collect_text(&tray("s1", two, PendingState::default(), true).unwrap(), &mut two_texts);
    assert!(two_texts.iter().any(|t| t == "Up next"));
    assert!(two_texts.iter().any(|t| t == "2"));
}

#[test]
fn tray_pending_set_mode_overlays_mode_and_spinner() {
    let list = FollowUpListRes {
        rev: 0,
        session_id: "s1".to_owned(),
        items: vec![item("a", FollowUpMode::Queue, FollowUpDelivery::Waiting, "hello")],
        paused: false,
    };
    let mut modes = BTreeMap::new();
    modes.insert("a".to_owned(), FollowUpMode::Steer);
    let pending = PendingState {
        adding: Vec::new(),
        modes,
    };
    let node = tray("s1", list, pending, true).unwrap();
    assert!(has_spinner(&node));
    let mut dropdowns = Vec::new();
    collect_dropdowns(&node, &mut dropdowns);
    assert_eq!(dropdowns.len(), 1);
    assert_eq!(dropdowns[0].0, "Steer");
}

#[test]
fn tray_delivery_notices_and_sending_state() {
    let list = FollowUpListRes {
        rev: 0,
        session_id: "s1".to_owned(),
        items: vec![
            item("a", FollowUpMode::Steer, FollowUpDelivery::Sending, "sending"),
            item("b", FollowUpMode::Steer, FollowUpDelivery::Waiting, "waiting"),
            item("c", FollowUpMode::Steer, FollowUpDelivery::Declined, "declined"),
            item("d", FollowUpMode::Hold, FollowUpDelivery::Unconfirmed, "unconfirmed"),
        ],
        paused: false,
    };
    let node = tray("s1", list, PendingState::default(), true).unwrap();
    let mut texts = Vec::new();
    collect_text(&node, &mut texts);
    assert!(texts.iter().any(|t| t == "Steering…"));
    assert!(texts.iter().any(|t| t == "Sends at the next opportunity"));
    assert!(
        texts
            .iter()
            .any(|t| t == "Agent didn't take this mid-turn. It will send next.")
    );
    assert!(
        texts
            .iter()
            .any(|t| t == "Delivery wasn't confirmed. Check before resending.")
    );
    let mut dropdowns = Vec::new();
    collect_dropdowns(&node, &mut dropdowns);
    assert_eq!(dropdowns.len(), 3);
    let declined_steer = dropdowns[1]
        .1
        .iter()
        .find(|entry| entry.label == "Steer")
        .unwrap();
    assert!(declined_steer.disabled);

    let paused_declined = FollowUpListRes {
        rev: 0,
        session_id: "s1".to_owned(),
        items: vec![item("c", FollowUpMode::Steer, FollowUpDelivery::Declined, "declined")],
        paused: true,
    };
    let mut paused_texts = Vec::new();
    collect_text(
        &tray("s1", paused_declined, PendingState::default(), true).unwrap(),
        &mut paused_texts,
    );
    assert!(
        paused_texts
            .iter()
            .any(|t| t == "Agent didn't take this mid-turn. It will send when you resume.")
    );
}

#[test]
fn tray_idle_disables_steer_and_labels_interrupt_send_now() {
    let list = FollowUpListRes {
        rev: 0,
        session_id: "s1".to_owned(),
        items: vec![item("a", FollowUpMode::Queue, FollowUpDelivery::Waiting, "later")],
        paused: false,
    };
    let node = tray("s1", list, PendingState::default(), false).unwrap();
    let mut dropdowns = Vec::new();
    collect_dropdowns(&node, &mut dropdowns);
    let steer = dropdowns[0]
        .1
        .iter()
        .find(|entry| entry.label == "Steer")
        .unwrap();
    assert!(steer.disabled);
    assert_eq!(
        steer.subtitle.as_deref(),
        Some("Available while the agent is working")
    );
    assert!(dropdowns[0].1.iter().any(|entry| entry.label == "Send now"));
}

#[test]
fn followup_reorder_drags_up_and_down_and_rejects_wrong_thread() {
    let host = FakeHost::default();
    let sid = "s-reorder";
    host.seed_studio(json!({ "selected_session_id": sid }));
    *host.followups_list.lock().unwrap() = json!({
        "session_id": sid,
        "paused": false,
        "items": [
            { "id": "a", "mode": "queue", "content": "one" },
            { "id": "b", "mode": "queue", "content": "two" },
            { "id": "c", "mode": "queue", "content": "three" },
            { "id": "d", "mode": "queue", "content": "four" }
        ]
    });

    let up = action(
        &host,
        "followup_reorder",
        json!({ "target": { "session_id": sid, "id": "a" }, "dragged": { "id": "c" } }),
    );
    assert!(up.ok);
    let down = action(
        &host,
        "followup_reorder",
        json!({ "target": { "session_id": sid, "id": "c" }, "dragged": { "id": "a" } }),
    );
    assert!(down.ok);
    let wrong = action(
        &host,
        "followup_reorder",
        json!({ "target": { "session_id": "other-thread", "id": "a" }, "dragged": { "id": "c" } }),
    );
    assert!(!wrong.ok);

    let applied = host.runtime_followups.lock().unwrap();
    assert_eq!(applied.len(), 2);
    assert_eq!(applied[0]["op"]["op"], "move");
    assert_eq!(applied[0]["op"]["id"], "c");
    assert_eq!(applied[0]["op"]["before_id"], "a");
    assert_eq!(applied[1]["op"]["op"], "move");
    assert_eq!(applied[1]["op"]["id"], "a");
    assert_eq!(applied[1]["op"]["before_id"], "d");
}

#[test]
fn move_followup_allows_waiting_steer_and_skips_sending() {
    let host = FakeHost::default();
    let sid = "s-move";
    host.seed_studio(json!({ "selected_session_id": sid }));
    *host.followups_list.lock().unwrap() = json!({
        "session_id": sid,
        "paused": false,
        "items": [
            { "id": "s", "mode": "steer", "delivery": "sending", "content": "in flight" },
            { "id": "w", "mode": "steer", "delivery": "waiting", "content": "waiting steer" },
            { "id": "q", "mode": "queue", "content": "queued" }
        ]
    });
    let res = action(
        &host,
        "followup_move_down",
        json!({ "session_id": sid, "id": "w" }),
    );
    assert!(res.ok);
    let applied = host.runtime_followups.lock().unwrap();
    assert_eq!(applied.len(), 1);
    assert_eq!(applied[0]["op"]["op"], "move");
    assert_eq!(applied[0]["op"]["id"], "w");
    assert!(applied[0]["op"]["before_id"].is_null());
}

fn media_list() -> serde_json::Value {
    json!({"session_id":"s1","paused":false,"items":[{
        "id":"one","mode":"queue","content":"hello",
        "images":[{"id":"a","name":"a.png","size_bytes":4,"mime_type":"image/png","data_base64":"YWJjZA=="}],
        "attachments":[
            {"id":"b","name":"b.png","size_bytes":4,"mime_type":"image/png"},
            {"id":"c","name":"c.txt","size_bytes":4,"mime_type":"text/plain"}
        ],
        "audio":[{"id":"d","name":"d.wav","size_bytes":4,"mime_type":"audio/wav","data_base64":"YWJjZA=="}]
    }]})
}

fn assert_media_strip(strip: &serde_json::Value) {
    assert_eq!(strip[0]["style"]["lightbox_group"], true);
    let images = strip[0]["children"].as_array().unwrap();
    assert_eq!(images.len(), 2);
    for image in images {
        assert_eq!(image["type"], "image");
        assert_eq!(image["width"], 24);
        assert_eq!(image["height"], 24);
        assert_eq!(image["lightbox"], true);
    }
    assert_eq!(images[0]["source"]["kind"], "base64");
    assert_eq!(images[1]["source"]["kind"], "download");
    assert_eq!(images[1]["source"]["payload"]["followup_id"], "one");
    assert_eq!(strip[1]["action_id"], "open_download");
    assert_eq!(strip[1]["label"], "c.txt");
}

#[test]
fn queued_media_groups_only_images_and_keeps_previews_when_sending() {
    for sending in [false, true] {
        let mut list: FollowUpListRes = serde_json::from_value(media_list()).unwrap();
        if sending {
            list.items[0].delivery = FollowUpDelivery::Sending;
        }
        let node = tray("s1", list, PendingState::default(), true).unwrap();
        let tree = serde_json::to_value(node).unwrap();
        let row = &tree["children"][0]["children"][0]["children"];
        assert_media_strip(&row[2]["children"]);
        if sending {
            assert_eq!(row.as_array().unwrap().len(), 4);
            assert_eq!(row[3]["value"], "Steering…");
        } else {
            assert!(
                row[3]["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|entry| entry["label"] == "Edit")
            );
            assert_eq!(row[4]["children"][0]["id"], "followup-edit-one");
            assert_eq!(row[4]["children"][1]["action_id"], "followup_remove");
        }
    }
}

#[test]
fn edit_takes_media_but_rejects_sending() {
    let host = FakeHost::default();
    host.seed_studio(json!({"selected_session_id":"s1"}));
    let payload = json!({"session_id":"s1","id":"one"});
    let mut list = media_list();
    list["items"][0]["delivery"] = json!("sending");
    *host.followups_list.lock().unwrap() = list;
    let error = action(&host, "followup_edit", payload.clone());
    assert!(!error.ok);
    assert!(error.message.unwrap().contains("already_sent"));
    assert!(error.data.get("composer_draft").is_none());
    *host.followups_list.lock().unwrap() = media_list();
    let res = action(&host, "followup_edit", payload);
    assert!(res.ok);
    let draft = &res.data["composer_draft"];
    assert_eq!(draft["field_id"], "prompt");
    assert_eq!(draft["text"], "hello");
    for key in ["images", "attachments", "audio"] {
        assert_eq!(draft[key][0]["id"], media_list()["items"][0][key][0]["id"]);
    }
    assert_eq!(host.followups_list.lock().unwrap()["items"], json!([]));
}

#[test]
fn queued_download_checks_session_and_full_file_membership() {
    let host = FakeHost::default();
    host.seed_studio(json!({"selected_session_id":"s1"}));
    *host.followups_list.lock().unwrap() = media_list();
    let mut payload = media_list()["items"][0]["attachments"][0].clone();
    payload["session_id"] = json!("s1");
    payload["followup_id"] = json!("one");
    let res = action(&host, "download_file", payload.clone());
    assert_eq!(res.data["download"]["bytes_base64"], "YWJjZA==");
    for key in ["session_id", "followup_id", "id", "name", "mime_type"] {
        let mut forged = payload.clone();
        forged[key] = json!("other");
        assert!(!action(&host, "download_file", forged).ok);
    }
}
