use super::*;

#[test]
fn xml_mime_types_are_sandboxed() {
    for mime in [
        "text/xml",
        "application/xml",
        "TEXT/XML; charset=utf-8",
        "image/svg+xml",
    ] {
        assert!(is_sandboxed_mime(mime), "{mime} should be sandboxed");
    }
    assert!(!is_sandboxed_mime("text/plain"));
}

#[test]
fn unsupported_codes_trigger_read_fallback() {
    for code in ["unknown_method", "unsupported", "not_supported"] {
        assert!(is_unsupported(&KernelError::plugin(code, "x")));
    }
    assert!(!is_unsupported(&KernelError::plugin("not_found", "x")));
    assert!(!is_unsupported(&KernelError::ServiceNotFound(
        "x".to_owned()
    )));
}

#[test]
fn staged_put_fallback_skips_size_rejections() {
    assert!(rejects_staged_name(&KernelError::plugin(
        "invalid_input",
        "x"
    )));
    assert!(!rejects_staged_name(&KernelError::plugin(
        "payload_too_large",
        "x"
    )));
    assert!(!rejects_staged_name(&KernelError::ServiceNotFound(
        "x".to_owned()
    )));
}

#[test]
fn ensure_private_dir_creates_real_directory() {
    let base = std::env::temp_dir().join(format!("nacho-files-unit-{}", std::process::id()));
    let dir = base.join("staging");
    ensure_private_dir(&dir).unwrap();
    assert!(dir.is_dir());
    ensure_private_dir(&dir).unwrap();
    let _ = std::fs::remove_dir_all(&base);
}

#[cfg(unix)]
#[test]
fn ensure_private_dir_rejects_symlinked_directory() {
    let base = std::env::temp_dir().join(format!("nacho-files-unit-link-{}", std::process::id()));
    let real = base.join("real");
    let link = base.join("link");
    std::fs::create_dir_all(&real).unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let err = ensure_private_dir(&link).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::InvalidInput);
    let _ = std::fs::remove_dir_all(&base);
}
