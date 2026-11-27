use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use sha2::{Digest, Sha256};

use crate::host::HostError;

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(crate) fn decode_base64(encoded: &str) -> Result<Vec<u8>, HostError> {
    STANDARD
        .decode(encoded.trim())
        .map_err(|error| HostError::new("invalid_base64", error.to_string()))
}

pub(crate) fn encode_base64(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

pub(crate) fn verify_sha256(bytes: &[u8], expected: &str) -> bool {
    sha256_hex(bytes) == expected.to_ascii_lowercase()
}
