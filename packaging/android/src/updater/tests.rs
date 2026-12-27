use super::*;
use serde_json::{from_value, json};

fn latest() -> Latest {
    from_value(json!({
        "package": PACKAGE, "version_code":42, "version_name":"0.1.42",
        "sha256":"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        "size":3, "git_sha":"a".repeat(40), "apk_url":APK, "min_worker_api":6
    }))
    .unwrap()
}

#[test]
fn only_prompt_production_for_newer_versions() {
    let mut local: Installed = from_value(json!({
        "package":PACKAGE, "version_code":41, "version_name":"0.1.41", "cache":"/cache"
    }))
    .unwrap();
    let mut remote = latest();
    assert!(local.automatic() && remote.available(&local).unwrap());
    local.package.push_str(".debug");
    assert!(!local.automatic());
    for code in [42, 43] {
        local.version_code = code;
        assert!(!remote.available(&local).unwrap());
    }
    remote.size = LIMIT + 1;
    assert!(remote.available(&local).is_err());
    remote.size = 3;
    remote.apk_url.push_str(".other");
    assert!(remote.available(&local).is_err());
}

#[tokio::test]
async fn verify_size_and_digest_retry_only_once() {
    let release = latest();
    for (chunks, expected, calls) in [
        (["abc", "bad"], true, 1),
        (["bad", "abc"], true, 2),
        (["bad", "bad"], false, 2),
        (["ab", "abcd"], false, 2),
    ] {
        let mut attempts = 0;
        let result = retry_mismatch(|retry| {
            attempts += 1;
            let mut check = Verification::default();
            let chunk = chunks[usize::from(retry)].as_bytes();
            std::future::ready(Ok(check.accept(&chunk[..1], &release)
                && check.accept(&chunk[1..], &release)
                && check.matches(&release)))
        })
        .await;
        assert_eq!(result.is_ok(), expected);
        assert_eq!(attempts, calls);
    }
}

#[test]
fn android_release_and_debug_environment() {
    let mut local: Installed = from_value(json!({
        "package":PACKAGE, "version_code":41, "version_name":"0.1.41", "cache":"/cache"
    }))
    .unwrap();
    let response = settings::checked(&local, Some(&latest()));
    assert!(response.env.self_update_supported);
    assert_eq!(response.env.install_kind.label(), "Android APK");
    let update = response.update.unwrap();
    assert_eq!(update.current_version, "0.1.41");
    assert_eq!(update.version, "0.1.42");
    assert_eq!(update.format, "apk");
    assert_eq!(update.download_url, APK);
    local.package.push_str(".debug");
    let debug = settings::checked(&local, Some(&latest()));
    assert!(!debug.env.self_update_supported && debug.update.is_none());
    assert_eq!(
        debug.env.managed_hint.as_deref(),
        Some("Debug build — install updates manually.")
    );
}

#[test]
fn only_background_checks_reuse_recent_results() {
    assert!(settings::use_cache(true, Duration::from_secs(899)));
    assert!(!settings::use_cache(true, Duration::from_secs(900)));
    assert!(!settings::use_cache(false, Duration::ZERO));
}

#[test]
fn update_bar_only_for_actionable_welcome_states() {
    use settings::Status;
    assert!(!Status::Idle.show_bar(true));
    for status in [
        Status::Ready(latest()),
        Status::Permission(latest()),
        Status::Installing("Downloading".into()),
    ] {
        assert!(status.show_bar(true));
        assert!(!status.show_bar(false));
        match status {
            Status::Ready(release) | Status::Permission(release) => {
                assert_eq!(release.version_code, 42)
            }
            Status::Installing(text) => assert_eq!(text, "Downloading"),
            Status::Idle => unreachable!(),
        }
    }
}
