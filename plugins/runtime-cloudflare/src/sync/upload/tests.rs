use super::*;

#[test]
fn skips_binary_extensions_and_decode_failures_only() {
    for path in [
        "image.WeBP",
        "icon.AVIF",
        "font.WoFf2",
        "app.AppImage",
        "lib.a",
        "pic.svgz",
    ] {
        assert!(!is_syncable_path(path));
    }
    for path in ["image.webp.txt", "file", "src/main.rs", "icon.svg"] {
        assert!(is_syncable_path(path));
    }
    for message in [
        "stream did not contain valid UTF-8",
        "invalid utf-8 sequence",
    ] {
        assert!(invalid_utf8(&HostError::new("read", message)));
    }
    assert!(!invalid_utf8(&HostError::new("read", "permission denied")));
}

#[test]
fn lockfile_and_maximum_file_fit_nonempty_encoded_batches() {
    let lock = "a".repeat(300 * 1024);
    let max = "b".repeat(MAX_SINGLE_FILE_BYTES);
    let files = Files::from([
        ("Cargo.lock".into(), lock),
        ("large".into(), max),
        ("quoted".into(), "\"".repeat(200 * 1024)),
    ]);
    for (path, text) in &files {
        assert!(
            uploadable_text(Ok(text.clone()), path, "ws")
                .unwrap()
                .is_some()
        );
    }
    let batches = batches(files.clone().into_iter(), &"a".repeat(64)).unwrap();
    assert_eq!(batches.len(), 2);
    for batch in &batches {
        assert!(!batch.files.is_empty());
        assert!(json_bytes(batch).unwrap() <= BATCH_MAX_BYTES);
    }
    let uploaded: Files = batches.into_iter().flat_map(|batch| batch.files).collect();
    assert_eq!(uploaded, files);
}

#[test]
fn skips_raw_or_escaped_oversize_and_retains_only_known_stamps() {
    for result in [
        Ok("x".repeat(MAX_SINGLE_FILE_BYTES + 1)),
        Ok("\0".repeat(400 * 1024)),
        Err(HostError::new("file_too_large", "too large")),
    ] {
        assert_eq!(uploadable_text(result, "known", "ws").unwrap(), None);
    }
    assert!(
        uploadable_text(
            Err(HostError::new("fs_io", "permission denied")),
            "known",
            "ws"
        )
        .is_err()
    );
    let old = Receipt {
        files: BTreeMap::from([("known".into(), Stamp::new("before"))]),
        ..Receipt::default()
    };
    let skipped = BTreeSet::from(["known".into(), "new".into()]);
    assert_eq!(
        snapshot_stamps(&Files::new(), skipped, Some(&old)),
        old.files
    );
}

#[test]
fn receipt_budget_includes_escaped_paths_and_deletions() {
    let stamp = Stamp::new(&"a".repeat(MAX_SINGLE_FILE_BYTES));
    let mut receipt = Receipt {
        revision: "r".repeat(64),
        parent: "p".repeat(64),
        project: "project".into(),
        files: (0..MAX_TOTAL_FILES)
            .map(|i| (format!("{i:050}"), stamp.clone()))
            .collect(),
        ..Receipt::default()
    };
    validate_receipt(&receipt, "ws").unwrap();
    let pending = Ack {
        revision: receipt.revision.clone(),
        staged: receipt.files.clone(),
    };
    assert!(json_bytes(&pending).unwrap() < json_bytes(&receipt).unwrap());
    receipt.deleted_files = (0..MAX_TOTAL_FILES)
        .map(|i| format!("{}-{i}", "\"".repeat(40)))
        .collect();
    assert!(validate_receipt(&receipt, "ws").is_err());
}
