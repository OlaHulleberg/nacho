use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoMeta {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub owner: String,
    #[serde(default)]
    pub description: String,
    pub url: String,
    pub public_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoPluginEntry {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub provides: Vec<String>,
    #[serde(default)]
    pub requires: Vec<String>,
    #[serde(default)]
    pub min_contracts_version: String,
    pub wasm_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_wasm_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_accept: Option<String>,
    pub sha256: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub source_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoIndexPayload {
    pub format_version: u32,
    pub repo: RepoMeta,
    pub generated_at: String,
    #[serde(default)]
    pub plugins: Vec<RepoPluginEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedRepoIndex {
    pub format_version: u32,
    pub repo: RepoMeta,
    pub generated_at: String,
    #[serde(default)]
    pub plugins: Vec<RepoPluginEntry>,
    pub signature: String,
}

pub fn generate_keypair() -> Result<(String, String, String), String> {
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).map_err(|err| format!("rng failed: {err}"))?;
    let signing = SigningKey::from_bytes(&seed);
    let verifying = signing.verifying_key();
    let priv_hex = encode_hex(&signing.to_bytes());
    let pub_hex = encode_hex(verifying.as_bytes());
    let fp = fingerprint(verifying.as_bytes());
    Ok((priv_hex, pub_hex, fp))
}

pub fn signing_key_from_hex(hex_str: &str) -> Result<SigningKey, String> {
    let bytes = decode_hex(hex_str.trim())?;
    let arr: [u8; 32] = bytes
        .try_into()
        .map_err(|_| "signing key must be 32 bytes (64 hex chars)".to_owned())?;
    Ok(SigningKey::from_bytes(&arr))
}

pub fn sign_payload(
    payload: RepoIndexPayload,
    key: &SigningKey,
) -> Result<SignedRepoIndex, String> {
    let canonical =
        serde_json::to_vec(&payload).map_err(|err| format!("canonical encode: {err}"))?;
    let sig = key.sign(&canonical);
    Ok(SignedRepoIndex {
        format_version: payload.format_version,
        repo: payload.repo,
        generated_at: payload.generated_at,
        plugins: payload.plugins,
        signature: encode_hex(&sig.to_bytes()),
    })
}

pub fn verify_signed(index: &SignedRepoIndex) -> Result<String, String> {
    let pub_bytes = decode_hex(index.repo.public_key.trim())?;
    let pub_arr: [u8; 32] = pub_bytes
        .try_into()
        .map_err(|_| "public key must be 32 bytes".to_owned())?;
    let verifying =
        VerifyingKey::from_bytes(&pub_arr).map_err(|err| format!("invalid public key: {err}"))?;
    let sig_bytes = decode_hex(index.signature.trim())?;
    let sig_arr: [u8; 64] = sig_bytes
        .try_into()
        .map_err(|_| "signature must be 64 bytes".to_owned())?;
    let signature = Signature::from_bytes(&sig_arr);
    let payload = RepoIndexPayload {
        format_version: index.format_version,
        repo: index.repo.clone(),
        generated_at: index.generated_at.clone(),
        plugins: index.plugins.clone(),
    };
    let canonical =
        serde_json::to_vec(&payload).map_err(|err| format!("canonical encode: {err}"))?;
    verifying
        .verify_strict(&canonical, &signature)
        .map_err(|err| format!("signature verification failed: {err}"))?;
    Ok(fingerprint(&pub_arr))
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    encode_hex(&digest)
}

pub fn fingerprint(pubkey_bytes: &[u8]) -> String {
    let digest = Sha256::digest(pubkey_bytes);
    let hex = encode_hex(&digest[..16]).to_ascii_uppercase();
    hex.as_bytes()
        .chunks(4)
        .filter_map(|chunk| std::str::from_utf8(chunk).ok())
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

pub fn decode_hex(input: &str) -> Result<Vec<u8>, String> {
    if !input.len().is_multiple_of(2) {
        return Err("hex string must have even length".to_owned());
    }
    let mut out = Vec::with_capacity(input.len() / 2);
    let bytes = input.as_bytes();
    for pair in bytes.as_chunks::<2>().0 {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn hex_nibble(ch: u8) -> Result<u8, String> {
    match ch {
        b'0'..=b'9' => Ok(ch - b'0'),
        b'a'..=b'f' => Ok(ch - b'a' + 10),
        b'A'..=b'F' => Ok(ch - b'A' + 10),
        _ => Err(format!("invalid hex char: {}", ch as char)),
    }
}

