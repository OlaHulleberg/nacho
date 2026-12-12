use std::collections::BTreeMap;
use std::io::Read;

use base64::{Engine, engine::general_purpose::STANDARD};
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use tar::Archive;

use crate::host::HostError;

const ROOT: &str = ".cloudflare/output/v1/";
const MAX_OUTPUT: u64 = 64 * 1024 * 1024;

fn allowed(path: &str) -> bool {
    let Some(relative) = path.strip_prefix(ROOT) else {
        return false;
    };
    match relative {
        "config.json"
        | "workers/default/worker.config.json"
        | "workers/default/bundle/entry.js"
        | "workers/default/bundle/entry.js.map" => true,
        _ => relative
            .strip_prefix("workers/default/bundle/")
            .and_then(|name| name.strip_suffix("-index_bg.wasm"))
            .is_some_and(|hash| hash.len() == 40 && hash.bytes().all(|b| b.is_ascii_hexdigit())),
    }
}

fn invalid() -> HostError {
    HostError::new(
        "cloudflare_bundle",
        "Invalid Worker Build Output archive or file list.",
    )
}

pub(crate) fn verify(bytes: &[u8], expected: &str) -> Result<(), HostError> {
    if format!("{:x}", Sha256::digest(bytes)) != expected {
        return Err(HostError::new(
            "cloudflare_bundle",
            "Worker SHA-256 mismatch.",
        ));
    }
    Ok(())
}

pub(crate) fn files(
    bytes: &[u8],
    mut hashes: BTreeMap<String, String>,
) -> Result<String, HostError> {
    if hashes.len() != 5
        || !hashes.keys().all(|name| allowed(name))
        || hashes.keys().filter(|name| name.ends_with(".wasm")).count() != 1
    {
        return Err(invalid());
    }
    let mut archive = Archive::new(GzDecoder::new(bytes).take(MAX_OUTPUT));
    let mut input = String::new();
    for entry in archive.entries().map_err(|_| invalid())? {
        let mut file = entry.map_err(|_| invalid())?;
        if !file.header().entry_type().is_file() {
            return Err(invalid());
        }
        let name = String::from_utf8(file.path_bytes().into_owned()).map_err(|_| invalid())?;
        let hash = hashes.remove(&name).ok_or_else(invalid)?;
        let mut content = Vec::new();
        file.read_to_end(&mut content).map_err(|_| invalid())?;
        verify(&content, &hash)?;
        let encoded = STANDARD.encode(content);
        input.push_str(&format!("{name}\n{}\n", encoded.len()));
        input.push_str(&encoded);
    }
    if !hashes.is_empty() {
        return Err(invalid());
    }
    Ok(input)
}
