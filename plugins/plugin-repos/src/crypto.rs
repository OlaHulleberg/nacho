use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest, Sha256};

use crate::host::HostError;
use crate::model::{RepoIndexPayload, SignedRepoIndex};

pub(crate) fn verify_index(
    index: &SignedRepoIndex,
    pinned_key: Option<&str>,
    expected_fingerprint: Option<&str>,
) -> Result<(String, String), HostError> {
    if index.format_version != 1 {
        return Err(HostError::new(
            "unsupported_format",
            format!("unsupported repo index format {}", index.format_version),
        ));
    }
    if index.is_unsigned() {
        if pinned_key.is_some() || expected_fingerprint.is_some() {
            return Err(HostError::new(
                "unsigned_index",
                "repository index is unsigned but a signing key is required",
            ));
        }
        return Ok((String::new(), String::new()));
    }
    let pub_hex = index.repo.public_key.trim().to_ascii_lowercase();
    if pinned_key.is_some_and(|pinned| !pinned.trim().eq_ignore_ascii_case(&pub_hex)) {
        return Err(HostError::new(
            "key_mismatch",
            "repository public key does not match pinned key",
        ));
    }
    let pub_arr: [u8; 32] = decode_hex(&pub_hex)?
        .try_into()
        .map_err(|_| HostError::new("invalid_key", "public key must be 32 bytes"))?;
    let fp = fingerprint(&pub_arr);
    if expected_fingerprint
        .is_some_and(|expected| normalize_fingerprint(expected) != normalize_fingerprint(&fp))
    {
        return Err(HostError::new(
            "fingerprint_mismatch",
            format!("repository fingerprint mismatch: got {fp}"),
        ));
    }
    verify_signature(index, &pub_arr)?;
    Ok((pub_hex, fp))
}

fn verify_signature(index: &SignedRepoIndex, public_key: &[u8; 32]) -> Result<(), HostError> {
    let verifying = VerifyingKey::from_bytes(public_key)
        .map_err(|err| HostError::new("invalid_key", err.to_string()))?;
    let sig_arr: [u8; 64] = decode_hex(index.signature.trim())?
        .try_into()
        .map_err(|_| HostError::new("invalid_signature", "signature must be 64 bytes"))?;
    let canonical = canonical_payload_bytes(index)?;
    verifying
        .verify_strict(&canonical, &Signature::from_bytes(&sig_arr))
        .map_err(|err| HostError::new("bad_signature", format!("signature rejected: {err}")))
}

pub(crate) fn canonical_payload_bytes(index: &SignedRepoIndex) -> Result<Vec<u8>, HostError> {
    let payload = RepoIndexPayload {
        format_version: index.format_version,
        repo: index.repo.clone(),
        generated_at: index.generated_at.clone(),
        plugins: index.plugins.clone(),
    };
    serde_json::to_vec(&payload).map_err(|err| HostError::new("encode", err.to_string()))
}

pub(crate) fn verify_artifact(
    bytes: &[u8],
    expected_hex: &str,
    checksum_optional: bool,
) -> Result<String, HostError> {
    let actual = sha256_hex(bytes);
    let expected = expected_hex.trim();
    if expected.is_empty() {
        if checksum_optional {
            return Ok(actual);
        }
        return Err(HostError::new(
            "missing_checksum",
            "repository entry has no sha256 checksum",
        ));
    }
    if !actual.eq_ignore_ascii_case(expected) {
        return Err(HostError::new(
            "checksum_mismatch",
            format!("wasm sha256 mismatch: expected {expected}, got {actual}"),
        ));
    }
    Ok(actual)
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    encode_hex(&digest)
}

pub(crate) fn fingerprint_from_hex(pubkey_hex: &str) -> String {
    decode_hex(pubkey_hex.trim())
        .map(|bytes| fingerprint(&bytes))
        .unwrap_or_default()
}

pub(crate) fn fingerprint(pubkey_bytes: &[u8]) -> String {
    let digest = Sha256::digest(pubkey_bytes);
    let hex = encode_hex(&digest[..16]).to_ascii_uppercase();
    hex.as_bytes()
        .chunks(4)
        .filter_map(|chunk| std::str::from_utf8(chunk).ok())
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn normalize_fingerprint(input: &str) -> String {
    input
        .chars()
        .filter(|ch| ch.is_ascii_hexdigit())
        .map(|ch| ch.to_ascii_uppercase())
        .collect()
}

pub(crate) fn is_compatible(min_required: &str, host_version: &str) -> bool {
    let min = min_required.trim();
    if min.is_empty() {
        return true;
    }
    parse_semver(host_version) >= parse_semver(min)
}

pub(crate) fn is_newer(candidate: &str, installed: &str) -> bool {
    parse_semver(candidate) > parse_semver(installed)
}

fn parse_semver(version: &str) -> (u64, u64, u64) {
    let core = version
        .trim()
        .trim_start_matches('v')
        .split('-')
        .next()
        .unwrap_or_default();
    let mut parts = core.split('.').map(|part| part.parse::<u64>().unwrap_or(0));
    let major = parts.next().unwrap_or(0);
    let minor = parts.next().unwrap_or(0);
    let patch = parts.next().unwrap_or(0);
    (major, minor, patch)
}

pub(crate) fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

pub(crate) fn decode_hex(input: &str) -> Result<Vec<u8>, HostError> {
    if !input.len().is_multiple_of(2) {
        return Err(HostError::new("invalid_hex", "hex string must have even length"));
    }
    let mut out = Vec::with_capacity(input.len() / 2);
    for pair in input.as_bytes().as_chunks::<2>().0 {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn hex_nibble(ch: u8) -> Result<u8, HostError> {
    match ch {
        b'0'..=b'9' => Ok(ch - b'0'),
        b'a'..=b'f' => Ok(ch - b'a' + 10),
        b'A'..=b'F' => Ok(ch - b'A' + 10),
        _ => Err(HostError::new(
            "invalid_hex",
            format!("invalid hex char: {}", ch as char),
        )),
    }
}
