use super::*;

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
