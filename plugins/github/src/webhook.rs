use hmac::{Hmac, KeyInit, Mac};
use nacho_kernel::{KernelError, Payload};
use serde::Deserialize;
use sha2::Sha256;

pub(crate) type Lookup = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;

#[derive(Deserialize)]
struct Verification {
    binding: String,
    signature: String,
    body: String,
}

pub(crate) fn verify(input: Payload, lookup: &Lookup) -> Result<Payload, KernelError> {
    let request: Verification = input.parse_json()?;
    let Some(suffix) = request.binding.strip_prefix("NACHO_HOOK_") else {
        return Payload::json(&false);
    };
    if suffix.len() != 32 || !suffix.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Payload::json(&false);
    }
    let valid = lookup(&request.binding)
        .filter(|secret| secret.trim().len() >= 16)
        .is_some_and(|secret| {
            matches_signature(&secret, &request.signature, request.body.as_bytes())
        });
    Payload::json(&valid)
}

fn matches_signature(secret: &str, signature: &str, body: &[u8]) -> bool {
    let Some(hex) = signature.strip_prefix("sha256=") else {
        return false;
    };
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    let mut tag = [0; 32];
    for (i, byte) in tag.iter_mut().enumerate() {
        let Ok(value) = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16) else {
            return false;
        };
        *byte = value;
    }
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    mac.update(body);
    mac.verify_slice(&tag).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_documented_vector_authenticates_the_exact_bytes_only() {
        let key = "It's a Secret to Everybody";
        let signature = "sha256=757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17";
        let body = b"Hello, World!";
        assert!(matches_signature(key, signature, body));
        assert!(!matches_signature(key, signature, b"Hello, World!\n"));
        assert!(!matches_signature("wrong", signature, body));
        assert!(!matches_signature(key, "", body));
        assert!(!matches_signature(key, &signature[7..], body));
    }
}
