#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output};

use super::*;
use crate::attachment_upload::{PendingUpload, UploadResult};
use nacho_contracts::file_store::MAX_INLINE_IMAGE_BYTES;

const ZIP: &str = "UEsDBBQAAAAAAAAAIQAwccWzBAAAAAQAAAAIAAAAZGF0YS5iaW7/AIABUEsBAhQDFAAAAAAAAAAhADBxxbMEAAAABAAAAAgAAAAAAAAAAAAAAIABAAAAAGRhdGEuYmluUEsFBgAAAAABAAEANgAAACoAAAAAAA==";

fn part(name: &str, bytes: &[u8]) -> UploadPart {
    UploadPart {
        session_id: "thread".to_owned(),
        file: AttachmentRef {
            id: format!("att_{}", std::process::id()),
            name: name.to_owned(),
            mime_type: "application/octet-stream".to_owned(),
            size_bytes: bytes.len() as u64,
        },
        bytes_base64: STANDARD.encode(bytes),
        pending: None,
    }
}

#[test]
fn completion_receipt_confirms_the_reference_without_echoing_bytes() {
    let upload = part("example.zip", &STANDARD.decode(ZIP).unwrap());
    let result = UploadResult::Complete(upload.file.clone());
    assert_eq!(
        serde_json::to_value(result).unwrap(),
        serde_json::json!({"complete":upload.file})
    );
}

#[test]
fn bad_parts_cannot_complete_an_attachment() {
    let mut req = part("bad", &[1, 2, 3]);
    req.bytes_base64 = "####".into();
    assert!(decode_part(&req).is_err());
    req.bytes_base64 = "AQI=".into();
    assert!(decode_part(&req).is_err());
    req.file.size_bytes = MAX_FILE_BYTES + 1;
    assert!(decode_part(&req).is_err());
    req.file.size_bytes = 2;
    req.pending = Some(PendingUpload {
        upload_id: "upload".into(),
        etags: vec!["a".into()],
    });
    assert!(decode_part(&req).is_err());
    assert_eq!(decode_part(&part("empty", &[])).unwrap(), Vec::<u8>::new());
}

#[test]
fn storage_and_destinations_are_confined_to_owner_session_and_id() {
    let key = object_key("owner", "thread", "att_1");
    assert_ne!(key, object_key("other", "thread", "att_1"));
    assert_ne!(key, object_key("owner", "other", "att_1"));
    assert_ne!(key, object_key("owner", "thread", "att_2"));
    let file = part("../../dir/$(touch foo);test.zip", &[]).file;
    let path = destination(&key, file).session_path.unwrap();
    assert!(path.starts_with("/tmp/nacho-input-"));
    assert_eq!(Path::new(&path).components().count(), 4);
    assert!(!path.contains(['$', ';', ' ']));
}

fn download(target: &ResolveForSessionRes, data: Vec<u8>, with_length: bool) -> bool {
    download_response(target, data, with_length, "200 OK")
        .0
        .status
        .success()
}

fn download_response(
    target: &ResolveForSessionRes,
    data: Vec<u8>,
    with_length: bool,
    status: &'static str,
) -> (Output, String) {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://{}/file/sentinel-ticket-token",
        server.local_addr().unwrap()
    );
    let req = sandbox_request("thread", &url, target).unwrap();
    assert_eq!(req.timeout_ms, 300_000);
    assert_eq!(req.backend, ExecBackendHint::Container);
    assert_eq!(req.session_id, "thread");
    assert!(req.workspace_files.is_empty());
    let address = server.local_addr().unwrap();
    let handle = std::thread::spawn(move || {
        let (mut client, _) = server.accept().unwrap();
        let mut request = String::new();
        for line in BufReader::new(&client).lines() {
            let line = line.unwrap();
            if line.is_empty() {
                break;
            }
            request.push_str(&line);
            request.push('\n');
        }
        if request.is_empty() {
            return request;
        }
        assert!(request.starts_with("GET /file/sentinel-ticket-token "));
        if with_length {
            write!(
                client,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n",
                data.len()
            )
            .unwrap();
        } else {
            write!(client, "HTTP/1.0 {status}\r\n\r\n").unwrap();
        }
        client.write_all(&data).unwrap();
        request
    });
    let output = Command::new("sh")
        .args(["-c", &req.code])
        .env("no_proxy", "*")
        .output()
        .unwrap();
    let _ = std::net::TcpStream::connect(address);
    let requested = handle.join().unwrap();
    if output.status.success() {
        assert!(!requested.is_empty());
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            target.session_path.as_deref().unwrap()
        );
    }
    (output, requested)
}

#[test]
fn attachment_download_sets_a_stable_user_agent() {
    let data = [0, 255, 42];
    let file = part("agent.bin", &data).file;
    let target = destination(&object_key("agent", "thread", &file.id), file);
    let (output, request) = download_response(&target, data.to_vec(), true, "200 OK");
    assert!(output.status.success());
    let headers = request.to_ascii_lowercase();
    assert!(
        headers
            .lines()
            .any(|line| line == "user-agent: nacho-sandbox-input/1.0")
    );
    assert!(!headers.contains("python-urllib"));
    let path = Path::new(target.session_path.as_ref().unwrap());
    assert_eq!(std::fs::read(path).unwrap(), data);
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(path.parent().unwrap()).unwrap();
}

#[test]
fn attachment_download_failures_report_a_safe_reason_without_the_ticket_token() {
    let file = part("denied.bin", &[1]).file;
    let target = destination(&object_key("denied", "thread", &file.id), file);
    let (output, _) =
        download_response(&target, b"error code: 1010".to_vec(), true, "403 Forbidden");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(
        stderr.trim(),
        "Failed to materialize sandbox attachment: http_403"
    );
    assert!(!stderr.contains("sentinel-ticket-token"));
    assert!(output.stdout.is_empty());
    assert_eq!(
        materialize_failure(
            output.status.code().unwrap(),
            "",
            &stderr,
            target.session_path.as_deref()
        )
        .as_deref(),
        Some("exit 1: http_403")
    );
    let path = Path::new(target.session_path.as_ref().unwrap());
    std::fs::remove_dir(path.parent().unwrap()).unwrap();
}

#[test]
fn materialize_failure_only_surfaces_allowlisted_reasons() {
    let expected = Some("/tmp/file");
    assert_eq!(materialize_failure(0, "/tmp/file\n", "", expected), None);
    assert_eq!(
        materialize_failure(0, "", "", expected).as_deref(),
        Some("exit 0: unexpected_output")
    );
    for (reason, message) in [
        ("timeout", "exit 1: timeout"),
        ("https://secret", "exit 1: exit"),
        ("", "exit 1: exit"),
        ("abcdefghijklmnopqrstuvwxyz1234567", "exit 1: exit"),
    ] {
        let stderr = format!("{MATERIALIZE_FAILURE_PREFIX}{reason}\n");
        assert_eq!(
            materialize_failure(1, "", &stderr, expected).as_deref(),
            Some(message)
        );
    }
}

#[test]
fn staged_zip_and_large_binary_reach_reported_linux_paths_byte_for_byte() {
    let large = (0..MAX_INLINE_IMAGE_BYTES + 4097)
        .map(|i| i as u8)
        .collect();
    for (name, data, with_length) in [
        ("example.zip", STANDARD.decode(ZIP).unwrap(), true),
        ("large.png", large, false),
        (".env", vec![], false),
        ("雪📦.bin", vec![0, 255, 128], false),
    ] {
        let mut req = part(name, &[]);
        req.file.size_bytes = data.len() as u64;
        let mut staged = Vec::new();
        for (number, chunk) in data.chunks(PART_BYTES as usize).enumerate() {
            req.pending = (number > 0).then(|| PendingUpload {
                upload_id: "upload".into(),
                etags: vec!["etag".into(); number],
            });
            req.bytes_base64 = STANDARD.encode(chunk);
            let wire = serde_json::to_vec(&req).unwrap();
            let received = serde_json::from_slice(&wire).unwrap();
            staged.extend(decode_part(&received).unwrap());
        }
        let key = object_key("owner", &req.session_id, &req.file.id);
        let target = destination(&key, req.file.clone());
        let input = nacho_durable_loop::attachments::ResolvedAttachmentInput {
            attachment: req.file,
            resolved: Some(target.clone()),
            bytes: None,
        };
        let (suffix, images) =
            nacho_durable_loop::attachments::resolve_turn_attachments(&[input], true, 0).unwrap();
        assert!(images.is_empty());
        let path = Path::new(target.session_path.as_ref().unwrap());
        assert!(download(&target, staged, with_length));
        assert!(suffix.starts_with(&format!("[Attachments: {} (", path.display())));
        assert_eq!(
            Sha256::digest(std::fs::read(path).unwrap()),
            Sha256::digest(&data)
        );
        assert!(!download(&target, vec![1], with_length));
        assert_eq!(std::fs::read(path).unwrap(), data);
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(path.parent().unwrap()).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn symlinked_input_directory_is_rejected() {
    use std::os::unix::fs::symlink;
    let file = part("unsafe.zip", &[0]).file;
    let key = object_key("symlink", "thread", &file.id);
    let target = destination(&key, file);
    let directory = Path::new(target.session_path.as_ref().unwrap())
        .parent()
        .unwrap();
    let outside = directory.with_extension("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::set_permissions(
        &outside,
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    symlink(&outside, directory).unwrap();
    let written = download(&target, vec![0], true);
    std::fs::remove_file(directory).unwrap();
    std::fs::remove_dir(outside).unwrap();
    assert!(!written);
}

#[test]
fn metadata_survives_missing_r2_fields_and_unicode() {
    let mut file = part("雪📦\x7f.zip", &[0, 255]).file;
    file.mime_type = "application/x-任意".into();
    let raw = encode_metadata(&file).unwrap();
    assert!(raw.bytes().all(|byte| (0x20..0x7f).contains(&byte)));
    assert!(raw.contains("\\u96EA\\uD83D\\uDCE6\\u007F"));
    let fields = std::collections::HashMap::from([(METADATA_KEY.to_owned(), raw)]);
    let meta = decode_metadata(&fields);
    assert_eq!(meta.as_ref(), Some(&file));
    assert!(head_is_valid(2, meta.clone(), &file));
    assert!(head_is_valid(2, None, &file));
    assert!(!head_is_valid(1, None, &file));
    assert!(!head_is_valid(2, Some(part("other", &[1, 2]).file), &file));
    assert_eq!(
        stored_metadata(2, meta, || Err(failed("unexpected lookup"))).unwrap(),
        file
    );
    assert!(stored_metadata(1, None, || Ok(Some(file))).is_err());
    assert!(stored_metadata(2, None, || Ok(None)).is_err());
}

#[test]
fn hidden_names_survive_except_directory_components() {
    for name in ["", ".", "..", ".env", ".gitignore", "...", ".🧰"] {
        let target = destination("key", part(name, &[]).file);
        let expected = match name {
            "" | "." | ".." => "file",
            ".🧰" => "._",
            _ => name,
        };
        assert!(Path::new(&target.session_path.unwrap()).ends_with(expected));
    }
}

#[test]
fn sqlite_fallback_and_cleanup_are_scoped_to_owner() {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    db.execute("CREATE TABLE kv (namespace TEXT, key TEXT, value TEXT)", [])
        .unwrap();
    let file = part(".env", &[]).file;
    let raw = serde_json::to_string(&file).unwrap();
    for owner in ["owner", "owner2"] {
        let key = object_key(owner, "thread", &file.id);
        db.execute(
            "INSERT INTO kv VALUES (?, ?, ?)",
            [METADATA_NAMESPACE, &key, &raw],
        )
        .unwrap();
    }
    let lookup = |owner| {
        use rusqlite::OptionalExtension;
        let key = object_key(owner, "thread", &file.id);
        stored_metadata(0, None, || {
            let raw: Option<String> = db
                .query_row(
                    "SELECT value FROM kv WHERE namespace=? AND key=?",
                    [METADATA_NAMESPACE, &key],
                    |row| row.get(0),
                )
                .optional()
                .unwrap();
            Ok(raw.map(|raw| serde_json::from_str(&raw).unwrap()))
        })
    };
    assert_eq!(lookup("owner").unwrap(), file);
    db.execute(CLEAR_METADATA, [METADATA_NAMESPACE, &prefix("owner")])
        .unwrap();
    assert!(lookup("owner").is_err());
    assert_eq!(lookup("owner2").unwrap(), file);
}
