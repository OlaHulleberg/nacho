use super::*;

impl FakeHost {
    pub(super) fn file_store(&self, method: &str, input: Value) -> Result<Value, HostError> {
        match method {
            "get_meta" => self
                .files
                .get(input["id"].as_str().unwrap())
                .cloned()
                .ok_or_else(|| HostError::new("not_found", "missing attachment")),
            "read_bytes" => Ok(json!({"bytes_base64":"/wA=", "size_bytes":2})),
            _ => Err(HostError::new("unknown", "unknown file store method")),
        }
    }
}

fn remote() -> (FakeHost, Value, Value) {
    let mut host = FakeHost::default();
    register(
        &host,
        target(
            "remote",
            "echo",
            "service.runtime.echo",
            50,
            RuntimeReadiness::Ready,
        ),
    );
    let image = json!({"id":"i","name":"i.png","size_bytes":2,"mime_type":"image/png"});
    let zip =
        json!({"id":"z","name":"z.zip","size_bytes":2,"mime_type":"application/octet-stream"});
    for mut file in [image.clone(), zip.clone()] {
        file["scope_id"] = json!("s");
        file["created_at_ms"] = json!(0);
        host.files.insert(file["id"].as_str().unwrap().into(), file);
    }
    (host, image, zip)
}

#[test]
fn remote_turn_keeps_non_inline_references_for_transport() {
    let (host, image, zip) = remote();
    let mut input = json!({
        "session_id":"s", "prompt":"inspect", "model_config":{"provider":"p","model":"m"},
        "attachments":[image,zip]
    });
    let result = ok(&host, "run_turn", input.clone());
    assert_eq!(result["attachments"], json!([zip]));
    assert_eq!(result["images"][0]["data_base64"], "/wA=");
    input["supports_vision"] = json!(false);
    assert_eq!(ok(&host, "run_turn", input.clone()), input);
    let steer = json!({"session_id":"s","content":"read","attachments":[image,zip]});
    let steered = ok(&host, "steer", steer);
    assert_eq!(steered["images"], result["images"]);
    assert_eq!(steered["attachments"], json!([zip]));
    for op in ["add", "edit"] {
        let apply = json!({"session_id":"s","op":{"op":op,"attachments":[image,zip]}});
        let applied = ok(&host, "followups_apply", apply);
        assert_eq!(applied["op"]["images"], result["images"]);
        assert_eq!(applied["op"]["attachments"], json!([zip]));
    }
}

#[test]
fn remote_cannot_forward_foreign_or_forged_references() {
    let (host, _, mut zip) = remote();
    let send = |session: &str, file: &Value| {
        call(
            &host,
            "steer",
            json!({
                "session_id":session,"content":"","attachments":[file]
            }),
        )
    };
    assert_eq!(send("other", &zip).unwrap_err().code, "invalid_attachment");
    zip["size_bytes"] = json!(42);
    assert_eq!(send("s", &zip).unwrap_err().code, "invalid_attachment");
    zip["id"] = json!("missing");
    assert!(send("s", &zip).is_err());
}

#[test]
fn vision_limit_keeps_the_overflow_image_for_staging() {
    use nacho_contracts::file_store::MAX_INLINE_IMAGES;
    let (host, image, _) = remote();
    let inline = json!({"id":"other","name":"other.png","mime_type":"image/png","size_bytes":2,"data_base64":"/wA="});
    let input = json!({
        "session_id":"s","prompt":"read","model_config":{"provider":"p","model":"m"},
        "images":vec![inline; MAX_INLINE_IMAGES],"attachments":[image]
    });
    assert_eq!(ok(&host, "run_turn", input.clone()), input);
}
