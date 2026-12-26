#![allow(clippy::unwrap_used)]

use super::*;
use nacho_contracts::file_store::AttachmentRef;

fn attached() -> RunTurnReq {
    let mut turn = request(2, Some(0));
    turn.attachments.push(AttachmentRef {
        id: "att_zip".into(),
        name: "archive.zip".into(),
        size_bytes: 3,
        mime_type: "application/octet-stream".into(),
    });
    turn
}

fn seed_file(host: &FakeHost, path: Option<&str>) {
    host.file_store_resolved.lock().unwrap().insert(
        "att_zip".into(),
        ResolveForSessionRes {
            session_path: path.map(str::to_owned),
            name: "archive.zip".into(),
            size_bytes: 3,
            mime_type: "application/octet-stream".into(),
        },
    );
}

#[test]
fn failed_or_empty_resolution_aborts_turn_instead_of_forwarding_an_id() {
    let host = FakeHost::default();
    for path in [None, Some(" ")] {
        let err = block_on(driver::run_turn(&host, attached())).unwrap_err();
        assert_eq!(err.code, "attachment_failed");
        assert!(err.message.contains("archive.zip"));
        seed_file(&host, path);
    }
    assert!(block_on(driver::run_turn(&host, attached())).is_err());
}

#[test]
fn checkpoint_contains_resolved_session_path_not_attachment_id() {
    let host = FakeHost::default();
    seed_file(&host, Some("/tmp/nacho-input-test/archive.zip"));
    block_on(driver::run_turn(&host, attached())).unwrap();
    let cp = block_on(store::load(&host, "session")).unwrap().unwrap();
    let prompt = &cp.messages.last().unwrap().content;
    assert!(prompt.contains(
        "[Attachments: /tmp/nacho-input-test/archive.zip (3 B, application/octet-stream)]"
    ));
    assert!(!prompt.contains("att_zip"));
}

#[test]
fn queued_image_uses_vision_only_when_supported() {
    let host = FakeHost::default();
    let mut turn = attached();
    turn.attachments[0].mime_type = "image/png".into();
    seed_file(&host, Some("/tmp/file"));
    host.file_store_bytes.lock().unwrap().insert(
        "att_zip".into(),
        ReadBytesRes {
            size_bytes: 3,
            bytes_base64: "//8A".to_owned(),
        },
    );
    let mut images = Vec::new();
    let suffix = block_on(crate::attachments::resolve(
        &host,
        "session",
        &turn.attachments,
        false,
        &mut images,
    ))
    .unwrap();
    assert!(images.is_empty() && suffix.contains("/tmp/file"));
    let suffix = block_on(crate::attachments::resolve(
        &host,
        "session",
        &turn.attachments,
        true,
        &mut images,
    ))
    .unwrap();
    assert!(suffix.is_empty());
    assert_eq!(images[0].data_base64, "//8A");
}
