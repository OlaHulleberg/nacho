use super::{public_key_hex, signed_index, unsigned_index};
use crate::crypto::{fingerprint_from_hex, sha256_hex, verify_artifact, verify_index};
use crate::manifest::{OFFICIAL_PUBLIC_KEY, OFFICIAL_REPO_ID, OFFICIAL_REPO_URL};
use crate::model::{RepoSource, SignedRepoIndex};

fn rejection(index: &SignedRepoIndex, key: Option<&str>, fingerprint: Option<&str>) -> String {
    verify_index(index, key, fingerprint).unwrap_err().code
}

#[test]
fn unsigned_index_is_accepted_when_unpinned() {
    let verified = verify_index(&unsigned_index(), None, None).unwrap();
    assert_eq!(verified, (String::new(), String::new()));
}

#[test]
fn unsigned_index_is_rejected_when_any_pin_is_set() {
    let index = unsigned_index();
    let fingerprint = fingerprint_from_hex(OFFICIAL_PUBLIC_KEY);
    for (key, expected) in [
        (Some(OFFICIAL_PUBLIC_KEY), None),
        (None, Some(fingerprint.as_str())),
        (Some(OFFICIAL_PUBLIC_KEY), Some(fingerprint.as_str())),
        (Some(""), None),
        (None, Some("not a fingerprint")),
    ] {
        assert_eq!(rejection(&index, key, expected), "unsigned_index");
    }
}

#[test]
fn signed_index_is_verified_with_and_without_pins() {
    let index = signed_index();
    let key = public_key_hex();
    let fingerprint = fingerprint_from_hex(&key);
    let expected = (key.clone(), fingerprint.clone());
    assert_eq!(verify_index(&index, None, None).unwrap(), expected);
    assert_eq!(
        verify_index(&index, Some(&key), Some(&fingerprint)).unwrap(),
        expected
    );
}

#[test]
fn signed_index_is_rejected_for_the_wrong_pin() {
    let index = signed_index();
    assert_eq!(
        rejection(&index, Some(OFFICIAL_PUBLIC_KEY), None),
        "key_mismatch"
    );
    let official = fingerprint_from_hex(OFFICIAL_PUBLIC_KEY);
    for expected in [official.as_str(), "zzz"] {
        assert_eq!(
            rejection(&index, None, Some(expected)),
            "fingerprint_mismatch"
        );
    }
}

#[test]
fn partially_signed_index_is_rejected() {
    let mut missing_signature = signed_index();
    missing_signature.signature.clear();
    assert_eq!(
        rejection(&missing_signature, None, None),
        "invalid_signature"
    );
    let mut missing_key = signed_index();
    missing_key.repo.public_key.clear();
    assert_eq!(rejection(&missing_key, None, None), "invalid_key");
}

#[test]
fn tampered_or_malformed_signature_is_rejected() {
    let mut tampered = signed_index();
    tampered.plugins[0].wasm_url = "https://evil.example/demo.wasm".to_owned();
    assert_eq!(rejection(&tampered, None, None), "bad_signature");
    let mut malformed = signed_index();
    malformed.signature = "not-hex!".to_owned();
    assert_eq!(rejection(&malformed, None, None), "invalid_hex");
}

#[test]
fn official_source_stays_pinned_without_a_stored_key() {
    let by_id = RepoSource {
        id: OFFICIAL_REPO_ID.to_owned(),
        ..RepoSource::default()
    };
    let by_url = RepoSource {
        url: OFFICIAL_REPO_URL.to_owned(),
        ..RepoSource::default()
    };
    for source in [by_id, by_url] {
        assert_eq!(source.pinned_key(), Some(OFFICIAL_PUBLIC_KEY));
        assert!(!source.is_unpinned());
    }
}

#[test]
fn artifact_checksum_is_only_optional_for_direct_urls() {
    let bytes = b"\0asm";
    let sha = sha256_hex(bytes);
    assert_eq!(verify_artifact(bytes, &sha, false).unwrap(), sha);
    assert_eq!(verify_artifact(bytes, "", true).unwrap(), sha);
    assert_eq!(
        verify_artifact(bytes, "", false).unwrap_err().code,
        "missing_checksum"
    );
    for optional in [false, true] {
        assert_eq!(
            verify_artifact(bytes, "00", optional).unwrap_err().code,
            "checksum_mismatch"
        );
    }
}
