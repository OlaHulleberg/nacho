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
