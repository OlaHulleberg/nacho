#![allow(clippy::expect_used)]

use std::sync::Mutex;

use nacho_contracts::services;
use nacho_contracts::ui::{UiNode, UiSurface};
use serde_json::{Value, json};

use super::{FakeHost, action, block_on, projects, provider_state, runtimes};
use crate::api;
use crate::manifest::SERVICE;

pub(super) fn remote_file(input: Value) -> Value {
    if input["id"] == "b".repeat(64) {
        return json!({
            "file":{"id":input["id"],"name":"video.mp4","mime_type":"video/mp4","size_bytes":524288000},
            "download_url":"temporary-download-location"
        });
    }
    json!({
        "file":{"id":input["id"],"name":"notes.txt","mime_type":"text/plain","size_bytes":1},
        "bytes_base64":"YQ=="
    })
}

#[test]
fn outputs_are_deduplicated_below_the_final_reply_only() {
    use super::{render, tool_event};
    let host = FakeHost {
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        ..FakeHost::default()
    };
    host.seed_studio(json!({"selected_session_id":"sess-tools"}));
    let file = json!({"session_id":"original-session","name":"report.pdf","mime_type":"application/pdf","size_bytes":2048,"id":"a".repeat(64)});
    let second = json!({"session_id":"original-session","name":"plot.png","mime_type":"image/png","size_bytes":524288000,"id":"b".repeat(64)});
    host.events.lock().expect("events").insert("sess-tools".into(), vec![
        tool_event(1, "user_message", json!({"content":"Make two files"})),
        tool_event(2, "assistant_attachment", file.clone()),
        tool_event(3, "assistant_message", json!({"content":"Still working"})),
        tool_event(4, "assistant_attachment", file),
        tool_event(5, "assistant_attachment", second),
        tool_event(6, "assistant_attachment", json!({"name":"malformed"})),
        tool_event(7, "assistant_message", json!({"content":"Here you go"})),
        tool_event(8, "user_message", json!({"content":"Next question"})),
        tool_event(9, "assistant_message", json!({"content":"See src/main.rs"})),
    ]);
    let tree = render(&host);
    assert_eq!(tree.matches("download_file").count(), 2);
    assert_eq!(tree.matches("attachments-7").count(), 1);
    assert_eq!(tree.matches("open_download").count(), 2);
    assert_eq!(tree.matches("original-session").count(), 4);
    assert!(!tree.contains("preview-7-"));
    assert!(!tree.contains("attachments-3") && !tree.contains("attachments-9"));
    assert!(tree.contains("PDF · 2 KB") && tree.contains("plot.png"));
    assert!(tree.contains("PNG · 500.0 MB"));
    assert!(tree.find("Here you go").expect("reply") < tree.find("report.pdf").expect("output"));
    assert!(tree.find("plot.png").expect("output") < tree.find("Next question").expect("user"));
    assert!(!tree.contains("malformed"));
}

#[test]
fn image_cards_offer_a_lightbox_thumbnail_and_separate_download_without_reading_files() {
    use super::{render, tool_event};
    let host = FakeHost {
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        ..FakeHost::default()
    };
    host.seed_studio(json!({"selected_session_id":"sess-tools"}));
    let image = json!({"session_id":"source","name":"plot.png","mime_type":"image/png",
        "size_bytes":2048,"id":"a".repeat(64)});
    let mut expired = image.clone();
    expired["id"] = json!("b".repeat(64));
    expired["expires_at_ms"] = json!(1);
    host.events.lock().expect("events").insert("sess-tools".into(), vec![
        tool_event(1, "user_message", json!({"content":"Draw"})),
        tool_event(2, "assistant_attachment", image),
        tool_event(3, "assistant_attachment", expired),
        tool_event(4, "assistant_message", json!({"content":"Here"})),
    ]);
    let tree = render(&host);
    assert_eq!(tree.matches("preview-4-").count(), 1);
    assert!(tree.contains(r#""kind":"download""#));
    assert!(tree.contains(r#""lightbox":true"#));
    assert_eq!(tree.matches("open_download").count(), 1);
    assert_eq!(tree.matches("download_file").count(), 1);
    assert!(tree.contains(r#""variant":"split_primary""#));
    assert!(tree.contains(r#""variant":"split_menu""#));
    assert!(!tree.contains("bytes_base64") && !tree.contains("download_url"));
    assert!(!host.calls.lock().expect("calls").iter().any(|call| call.ends_with(".read_attachment")));
}

#[test]
fn downloads_follow_the_original_thread_not_the_current_selection() {
    let host = FakeHost {
        runtimes: Mutex::new(runtimes(true)),
        ..FakeHost::default()
    };
    host.seed_studio(json!({"selected_session_id":"another-thread"}));
    host.assignments.lock().expect("assignments").insert("source".into(), "remote".into());
    let payload = json!({"session_id":"source", "id":"a".repeat(64), "name":"notes.txt"});
    let res = action(&host, "download_file", payload.clone());
    assert!(res.ok);
    assert_eq!(res.data["download"]["bytes_base64"], "YQ==");
    let opened = action(&host, "open_download", payload.clone());
    assert!(opened.ok);
    assert_eq!(opened.data, res.data);
    let large = json!({"session_id":"source", "id":"b".repeat(64), "name":"video.mp4"});
    let link = action(&host, "download_file", large);
    assert!(link.ok);
    assert_eq!(link.data["download"]["download_url"], "temporary-download-location");
    assert!(link.data["download"].get("bytes_base64").is_none());
    host.runtimes.lock().expect("runtimes").runtimes.retain(|r| r.id != "remote");
    let missing = action(&host, "download_file", payload);
    assert!(!missing.ok);
    assert!(!host.calls.lock().expect("calls").iter().any(|call| call == "service.tools.read_attachment"));
}

const IMAGE_ID: &str = "att_0123456789abcdef0123456789abcdef";
const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8Xw8AAwMCAO+ip1sAAAAASUVORK5CYII=";

fn image_ref(id: &str) -> Value {
    json!({"id":id, "name":"image.png", "mime_type":"image/png", "size_bytes":68})
}

pub(super) fn stored_image(method: &str, input: Value) -> Result<Value, super::HostError> {
    let id = input["id"].as_str().unwrap_or_default();
    if !matches!(id, IMAGE_ID | "att_other") {
        return Err(super::HostError::new("not_found", "unavailable"));
    }
    match method {
        "get_meta" => {
            let mut meta = image_ref(id);
            meta["created_at_ms"] = json!(1);
            meta["scope_id"] = json!(if id == IMAGE_ID { "default" } else { "another-session" });
            Ok(meta)
        }
        "read_bytes" => {
            assert_eq!(id, IMAGE_ID);
            assert_eq!(input["max_bytes"], 68);
            Ok(json!({"bytes_base64": PNG, "size_bytes":68}))
        }
        _ => Err(super::HostError::new("unknown", method)),
    }
}

fn history_host(session: &str, messages: Vec<Value>) -> FakeHost {
    let host = FakeHost {
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        kernel: Mutex::new(file_store_kernel_status(true)),
        ..FakeHost::default()
    };
    host.seed_studio(json!({"selected_session_id":session}));
    let events = messages
        .into_iter()
        .enumerate()
        .map(|(i, payload)| nacho_contracts::session::SessionEvent {
            session_id: session.into(),
            seq: i as u64 + 1,
            kind: "user_message".into(),
            payload,
        })
        .collect();
    host.events.lock().expect("events").insert(session.into(), events);
    host
}

#[test]
fn stored_uploads_join_inline_images_in_one_history_gallery() {
    let mut inline = image_ref("img_inline");
    inline["data_base64"] = json!(PNG);
    let doc = json!({"id":"notes","name":"notes.txt","mime_type":"text/plain","size_bytes":8});
    let host = history_host(
        "gallery-mixed",
        vec![json!({
            "content":"Compare", "images":[inline],
            "attachments":[image_ref("img_inline"), image_ref(IMAGE_ID), doc, image_ref(IMAGE_ID)]
        })],
    );
    let tree = super::render(&host);
    assert_eq!(tree.matches("image_gallery").count(), 1);
    assert_eq!(tree.matches(PNG).count(), 2);
    assert!(tree.contains("Compare\\n[notes.txt]"));
    assert!(!tree.contains("[image.png]"));
    let calls = host.calls.lock().expect("calls");
    assert_eq!(calls.iter().filter(|c| c.ends_with(".read_bytes")).count(), 1);
}

#[test]
fn legacy_image_only_and_mixed_uploads_reopen_by_id_without_reading_paths() {
    let marker = format!("image.png (id: {IMAGE_ID}, 68 B, image/png)");
    let path = format!("/uploads/default/{IMAGE_ID}/image.png (68 B, image/png)");
    let host = history_host(
        "gallery-legacy",
        vec![
            json!({"content":format!("[Attachments: {marker}]")}),
            json!({"content":format!("Check this\n\n[Attachments: {path}, notes.txt (id: att_2, 1 KB, text/plain)]")}),
        ],
    );
    let tree = super::render(&host);
    assert_eq!(tree.matches("image_gallery").count(), 2);
    assert_eq!(tree.matches(PNG).count(), 2);
    assert!(!tree.contains("/uploads") && !tree.contains(&marker));
    assert!(tree.contains("Check this") && tree.contains("notes.txt"));
    assert!(!tree.contains("\"id\":\"user-1\""));
}

#[test]
fn missing_oversized_or_out_of_scope_uploads_keep_filenames_without_reading_bytes() {
    let mut large = image_ref(IMAGE_ID);
    large["size_bytes"] = json!(11 * 1024 * 1024);
    large["name"] = json!("large.png");
    let host = history_host(
        "gallery-unavailable",
        vec![
            json!({"content":"Check", "attachments":[image_ref("att_other"), image_ref("missing"), large]}),
            json!({"content":format!("[Attachments: different.png (id: {IMAGE_ID}, 68 B, image/png)]")}),
            json!({"content":"[Attachments: /arbitrary/photo.png (68 B, image/png)]"}),
        ],
    );
    let tree = super::render(&host);
    assert!(!tree.contains("image_gallery"));
    assert!(tree.contains("[image.png]") && tree.contains("[large.png]"));
    assert!(tree.contains("different.png") && tree.contains("/arbitrary/photo.png"));
    assert!(!host.calls.lock().expect("calls").iter().any(|c| c.ends_with(".read_bytes")));
}

fn file_store_kernel_status(active: bool) -> Value {
    let state = if active { "Active" } else { "Disabled" };
    json!({
        "plugins": [
            {
                "id": "nacho.file-store-local",
                "version": "0.1.0",
                "provides": [services::FILE_STORE],
                "requires": [services::STORAGE],
                "state": state
            }
        ]
    })
}

fn find_composer_scope(node: &UiNode) -> Option<Option<String>> {
    match node {
        UiNode::Composer {
            attachment_scope, ..
        } => Some(attachment_scope.clone()),
        UiNode::Box { children, .. }
        | UiNode::Clickable { children, .. }
        | UiNode::Scroll { children, .. }
        | UiNode::Column { children, .. }
        | UiNode::Row { children, .. }
        | UiNode::Card { children, .. } => children.iter().find_map(find_composer_scope),
        UiNode::SplitPane { first, second, .. } => {
            find_composer_scope(first).or_else(|| find_composer_scope(second))
        }
        _ => None,
    }
}

fn composer_scope(host: &FakeHost) -> Option<String> {
    let value = block_on(api::dispatch(host, SERVICE, "render_ui", Value::Null)).expect("render");
    let surface: UiSurface = serde_json::from_value(value).expect("surface");
    find_composer_scope(&surface.root).expect("composer")
}

#[test]
fn composer_sets_attachment_scope_only_when_file_store_is_active() {
    let inactive = FakeHost {
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        kernel: Mutex::new(file_store_kernel_status(false)),
        ..FakeHost::default()
    };
    assert_eq!(composer_scope(&inactive), None);

    let active = FakeHost {
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        kernel: Mutex::new(file_store_kernel_status(true)),
        ..FakeHost::default()
    };
    assert_eq!(composer_scope(&active).as_deref(), Some("default"));

    active.seed_studio(json!({ "selected_session_id": "sess-42" }));
    assert_eq!(composer_scope(&active).as_deref(), Some("sess-42"));
}

#[test]
fn send_prompt_forwards_attachments_on_run_turn_without_resolving() {
    let mut providers = provider_state(true);
    providers["active_supports_vision"] = json!(true);
    let host = FakeHost {
        providers: Mutex::new(providers),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        ..FakeHost::default()
    };

    let res = action(
        &host,
        "send_prompt",
        json!({
            "fields": { "prompt": "review these" },
            "attachments": [
                { "id": "att_1", "name": "report.pdf", "mime_type": "application/pdf", "size_bytes": 2048 },
                { "id": "att_2", "name": "shot.png", "mime_type": "image/png", "size_bytes": 8 }
            ]
        }),
    );
    assert!(res.ok);

    let turns = host.runtime_turns.lock().expect("turns");
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].prompt, "review these");
    assert!(turns[0].images.is_empty());
    assert_eq!(turns[0].attachments.len(), 2);
    assert_eq!(turns[0].attachments[0].id, "att_1");
    assert_eq!(turns[0].attachments[1].id, "att_2");
    let calls = host.calls.lock().expect("calls");
    assert!(!calls.iter().any(|c| c.starts_with(services::FILE_STORE)));
}

#[test]
fn send_prompt_during_running_turn_forwards_attachments_on_steer() {
    let host = FakeHost {
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(false)),
        projects: Mutex::new(projects()),
        running: Mutex::new(true),
        ..FakeHost::default()
    };
    host.seed_studio(json!({ "selected_session_id": "sess-run" }));

    let res = action(
        &host,
        "send_prompt",
        json!({
            "fields": { "prompt": "also check this" },
            "attachments": [
                { "id": "att_9", "name": "notes.md", "mime_type": "text/markdown", "size_bytes": 128 }
            ]
        }),
    );
    assert!(res.ok);

    let calls = host.runtime_followups.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["op"]["mode"], "interrupt");
    assert_eq!(calls[0]["op"]["content"], "also check this");
    assert_eq!(calls[0]["op"]["attachments"][0]["id"], "att_9");
    let calls = host.calls.lock().expect("calls");
    assert!(!calls.iter().any(|c| c.starts_with(services::FILE_STORE)));
}

#[test]
fn dates_and_retention_setting_apply_only_to_assistant_outputs() {
    use super::{render, tool_event};
    let host = FakeHost {
        runtimes: Mutex::new(runtimes(true)),
        providers: Mutex::new(provider_state(true)),
        projects: Mutex::new(projects()),
        ..FakeHost::default()
    };
    host.seed_studio(json!({"active_view":"settings","settings_tab":"attachments"}));
    assert!(render(&host).contains("attachment-retention-30"));
    assert!(!action(&host, "set_attachment_retention", json!({"days":0})).ok);
    assert!(action(&host, "set_attachment_retention", json!({"days":90})).ok);
    assert_eq!(host.studio()["attachment_retention_days"], 90);
    host.seed_studio(json!({"selected_session_id":"sess-tools"}));
    let file = |id: &str, ms: u64| json!({"name":"output.txt","mime_type":"text/plain","size_bytes":1,"id":id.repeat(64),"session_id":"sess-tools","expires_at_ms":ms});
    let expired = file("a", 1);
    host.events.lock().expect("events").insert(
        "sess-tools".into(),
        vec![
            tool_event(1, "user_message", json!({"content":"Make two files"})),
            tool_event(2, "assistant_attachment", expired.clone()),
            tool_event(3, "assistant_attachment", file("b", 4102444800000)),
            tool_event(4, "assistant_message", json!({"content":"Done"})),
        ],
    );
    let tree = render(&host);
    assert!(tree.contains("Expired 1970-01-01 00:00 UTC"));
    assert!(tree.contains("Expires 2100-01-01 00:00 UTC"));
    assert_eq!(tree.matches("download_file").count(), 1);
    assert!(!action(&host, "open_download", expired.clone()).ok);
    assert!(!action(&host, "download_file", expired).ok);
}
