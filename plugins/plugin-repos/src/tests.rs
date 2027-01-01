mod flows;
mod mock_host;
mod trust;
mod urls;

use ed25519_dalek::{Signer, SigningKey};

use crate::crypto::{canonical_payload_bytes, encode_hex};
use crate::model::SignedRepoIndex;

fn unsigned_index() -> SignedRepoIndex {
    serde_json::from_value(serde_json::json!({
        "format_version": 1,
        "repo": { "name": "Extras" },
        "plugins": [{
            "id": "extras.demo",
            "name": "Demo",
            "version": "1.0.0",
            "wasm_url": "https://example.com/demo.wasm"
        }]
    }))
    .unwrap()
}

fn signing_key() -> SigningKey {
    SigningKey::from_bytes(&[7; 32])
}

fn public_key_hex() -> String {
    encode_hex(signing_key().verifying_key().as_bytes())
}

fn signed_index() -> SignedRepoIndex {
    let mut index = unsigned_index();
    index.repo.public_key = public_key_hex();
    let payload = canonical_payload_bytes(&index).unwrap();
    index.signature = encode_hex(&signing_key().sign(&payload).to_bytes());
    index
}
