use super::*;
use crate::attachment_upload::PART_BYTES;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use nacho_contracts::file_store::{MAX_INLINE_IMAGE_BYTES, ReadChunkReq};

pub(super) fn read_chunk(input: Value) -> Result<Value, HostError> {
    let req: ReadChunkReq = decode(input)?;
    assert_eq!(req.session_id, "s");
    assert!(req.length <= PART_BYTES);
    if req.file.id == "missing" {
        return Err(HostError::new("not_found", "Missing local file"));
    }
    let bytes: Vec<_> = (req.offset..req.offset + req.length)
        .map(|i| i as u8)
        .collect();
    Ok(json!({"size_bytes": req.length, "bytes_base64": STANDARD.encode(bytes)}))
}

fn request(method: &str, op: &str, file: &Value) -> Value {
    match method {
        "run_turn" => json!({
            "session_id":"s","prompt":"read","model_config":{"provider":"p","model":"m"},
            "attachments":[file]
        }),
        "steer" => json!({"session_id":"s","content":"read","attachments":[file]}),
        _ => {
            json!({"session_id":"s","op":{"op":op,"id":"f","mode":"queue","content":"read","attachments":[file]}})
        }
    }
}

fn reply(body: Value) -> Value {
    json!({"status":200, "body":body.to_string()})
}

fn turn_response() -> Value {
    let done = json!({"type":"done","turn":{
        "session_id":"s","turn_id":1,"step":1,"steps_executed":1,
        "phase":{"phase":"completed","answer":"done"}
    }});
    json!({"status":200,"headers":{"x-nacho-replay-caught-up":"1"},"body":format!("data: {done}")})
}

#[test]
fn all_cloud_inputs_wait_for_upload_and_send_only_refs() {
    let file = json!({"id":"a","name":"archive.zip","mime_type":"application/octet-stream","size_bytes":256});
    for (method, op) in [
        ("run_turn", ""),
        ("steer", ""),
        ("followups_apply", "add"),
        ("followups_apply", "edit"),
    ] {
        let host = with_config();
        let response = match method {
            "run_turn" => turn_response(),
            "steer" => reply(json!({"queued":1})),
            _ => reply(json!({"session_id":"s","items":[],"paused":false})),
        };
        *host.http_responses.lock().unwrap() = [reply(json!({"complete":file})), response].into();
        dispatch(&host, method, request(method, op, &file)).unwrap();
        let requests = host.http_requests();
        assert_eq!(
            requests[0]["url"],
            format!("{}/sessions/s/attachments", worker_url())
        );
        assert_eq!(requests[0]["headers"]["authorization"], "Bearer ndev_test");
        let part: Value = serde_json::from_str(requests[0]["body"].as_str().unwrap()).unwrap();
        assert_eq!(part["file"], file);
        assert_eq!(
            part["bytes_base64"],
            STANDARD.encode((0..=255).collect::<Vec<u8>>())
        );
        let body = requests[1]["body"].as_str().unwrap();
        assert!(body.contains("archive.zip"));
        assert!(!body.contains("bytes_base64"));
    }
}

#[test]
fn large_non_inline_image_is_split_without_gaps_or_duplicate_bytes() {
    let size = MAX_INLINE_IMAGE_BYTES + 73;
    let file = json!({"id":"a","name":"large.png","mime_type":"image/png","size_bytes":size});
    check_parts(file, size);
}

#[test]
fn multipart_zip_and_empty_dotfile_use_extended_timeout() {
    for (name, size) in [("雪.zip", 8_400_000), (".env", 0)] {
        let file = json!({"id":"z","name":name,"mime_type":"application/zip","size_bytes":size});
        check_parts(file, size);
    }
}

fn check_parts(file: Value, size: u64) {
    let host = with_config();
    let mut responses = host.http_responses.lock().unwrap();
    for i in 1..size.div_ceil(PART_BYTES) {
        responses.push_back(reply(
            json!({"continue":{"upload_id":"u","etags":vec!["tag";i as usize]}}),
        ));
    }
    responses.push_back(reply(json!({"complete":file})));
    responses.push_back(turn_response());
    drop(responses);
    dispatch(&host, "run_turn", request("run_turn", "", &file)).unwrap();
    let mut offset = 0;
    let mut count = 0;
    for request in host
        .http_requests()
        .iter()
        .filter(|req| req["url"].as_str().unwrap().ends_with("/attachments"))
    {
        count += 1;
        assert_eq!(request["timeout_ms"], 300_000);
        let body: Value = serde_json::from_str(request["body"].as_str().unwrap()).unwrap();
        assert_eq!(body["file"], file);
        let bytes = STANDARD
            .decode(body["bytes_base64"].as_str().unwrap())
            .unwrap();
        assert!(
            bytes
                .iter()
                .copied()
                .eq((offset..).map(|i| i as u8).take(bytes.len()))
        );
        offset += bytes.len();
    }
    assert_eq!(count, size.div_ceil(PART_BYTES).max(1));
    assert_eq!(offset as u64, size);
}

#[test]
fn failed_upload_or_missing_bytes_prevent_dispatch() {
    let mut file = json!({"id":"a","name":"a.zip","mime_type":"application/zip","size_bytes":2});
    for response in [
        json!({"status":503,"body":"R2 unavailable"}),
        reply(json!({})),
        reply(json!({"complete":null})),
    ] {
        let host = with_config();
        *host.http.lock().unwrap() = Some(response);
        let err = dispatch(&host, "steer", request("steer", "", &file)).unwrap_err();
        assert_eq!(err.code, "attachment_upload");
        assert_eq!(host.http_requests().len(), 1);
    }
    file["id"] = json!("missing");
    let host = with_config();
    let err = dispatch(&host, "run_turn", request("run_turn", "", &file)).unwrap_err();
    assert!(err.message.contains("Missing local file"));
    assert!(host.http_requests().is_empty());
}
