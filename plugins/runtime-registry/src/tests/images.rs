use super::*;
use nacho_contracts::file_store::{MAX_INLINE_IMAGE_BYTES, MAX_INLINE_IMAGES};

fn file(id: &str) -> Value {
    json!({"id":id, "name":"shot.png", "mime_type":"image/png", "size_bytes":8})
}

fn inline(id: &str) -> Value {
    let mut image = file(id);
    image["data_base64"] = json!("iVBORw0KGgo=");
    image
}

pub(super) fn file_store(method: &str, input: Value) -> Result<Value, HostError> {
    let id = input["id"].as_str().unwrap();
    match method {
        "get_meta" if id != "missing" => {
            let mut meta = file(id);
            meta["created_at_ms"] = json!(1);
            meta["scope_id"] = json!(if id == "foreign" { "elsewhere" } else { "s" });
            Ok(meta)
        }
        "read_bytes" => {
            assert_eq!(input["max_bytes"], 8);
            assert!(matches!(id, "image" | "short"));
            let size = if id == "short" { 7 } else { 8 };
            Ok(json!({"bytes_base64":"iVBORw0KGgo=", "size_bytes":size}))
        }
        _ => Err(HostError::new("not_found", "unavailable")),
    }
}

fn echo(id: &str) -> FakeHost {
    let host = FakeHost::default();
    register(
        &host,
        target(
            id,
            "echo",
            "service.runtime.echo",
            50,
            RuntimeReadiness::Ready,
        ),
    );
    host
}

fn turn() -> Value {
    json!({
        "session_id": "s", "prompt":"compare",
        "model_config":{"provider":"p","model":"m"},
        "supports_vision":true,
        "attachments":[file("image")]
    })
}

#[test]
fn remote_turn_inlines_once_and_preserves_other_files() {
    let host = echo("remote");
    let mut input = turn();
    let mut image = file("image");
    image["mime_type"] = json!("IMAGE/PNG; charset=binary");
    let document = json!({"id":"doc","name":"a.pdf","mime_type":"application/pdf","size_bytes":12});
    input["images"] = json!([inline("existing")]);
    input["attachments"] = json!([document, file("existing"), image, file("image")]);
    let sent = ok(&host, "run_turn", input);
    assert_eq!(sent["images"], json!([inline("existing"), inline("image")]));
    assert_eq!(sent["attachments"], json!([document]));
    assert_eq!(sent["prompt"], "compare");
    assert_eq!(
        host.calls()
            .iter()
            .filter(|s| s.ends_with(".read_bytes"))
            .count(),
        1
    );
}

#[test]
fn remote_steers_and_queued_adds_and_edits_include_image_bytes() {
    let host = echo("remote");
    let body = json!({"session_id":"s","content":"look","attachments":[file("image")]});
    let sent = ok(&host, "steer", body);
    assert_eq!(sent["images"], json!([inline("image")]));
    assert_eq!(sent["attachments"], json!([]));
    for operation in ["add", "edit"] {
        let input = json!({"session_id":"s","op":{
            "op":operation, "id":"a", "mode":"queue", "content":"look",
            "attachments":[file("image")]
        }});
        let sent = ok(&host, "followups_apply", input);
        assert_eq!(sent["op"]["images"], json!([inline("image")]));
        assert_eq!(sent["op"]["attachments"], json!([]));
    }
}

#[test]
fn local_text_only_and_capped_turns_skip_file_reads() {
    for (id, vision, count) in [
        ("local", true, 0),
        ("remote", false, 0),
        ("remote", true, MAX_INLINE_IMAGES),
    ] {
        let host = echo(id);
        let mut input = turn();
        input["supports_vision"] = json!(vision);
        input["images"] = json!(vec![inline("existing"); count]);
        let sent = ok(&host, "run_turn", input);
        assert_eq!(sent["attachments"], json!([file("image")]));
        assert!(
            !host
                .calls()
                .iter()
                .any(|s| s.starts_with(services::FILE_STORE))
        );
    }
}

#[test]
fn invalid_or_unavailable_uploads_remain_references() {
    let host = echo("remote");
    let mut input = turn();
    let mut large = file("large");
    large["size_bytes"] = json!(MAX_INLINE_IMAGE_BYTES + 1);
    let mut wrong = file("wrong");
    wrong["name"] = json!("different.png");
    let refs = json!([
        large,
        wrong,
        file("missing"),
        file("foreign"),
        file("short")
    ]);
    input["attachments"] = refs.clone();
    let sent = ok(&host, "run_turn", input);
    assert_eq!(sent["attachments"], refs);
    assert!(sent.get("images").is_none());
}
