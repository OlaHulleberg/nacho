mod storefront;

use std::fmt::Write as _;
use std::sync::OnceLock;

use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use worker::{Context, Env, Headers, Method, Request, Response, Result, event};

const INDEX_JSON: &str = include_str!("../repo-index.json");
const INDEX_CACHE_CONTROL: &str = "public, max-age=60, s-maxage=300";

#[derive(Debug, Deserialize)]
pub(crate) struct RepoIndexView {
    pub(crate) repo: RepoMetaView,
    pub(crate) generated_at: String,
    #[serde(default)]
    pub(crate) plugins: Vec<PluginEntryView>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct RepoMetaView {
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) owner: String,
    #[serde(default)]
    pub(crate) description: String,
    pub(crate) url: String,
    pub(crate) public_key: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct PluginEntryView {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) version: String,
    #[serde(default)]
    pub(crate) summary: String,
    #[serde(default)]
    pub(crate) category: String,
    #[serde(default)]
    pub(crate) provides: Vec<String>,
    #[serde(default)]
    pub(crate) requires: Vec<String>,
    pub(crate) wasm_url: String,
    pub(crate) sha256: String,
    #[serde(default)]
    pub(crate) size_bytes: u64,
    #[serde(default)]
    pub(crate) source_url: String,
    #[serde(default)]
    pub(crate) icon: Option<String>,
}

#[event(fetch)]
async fn fetch(req: Request, _env: Env, _ctx: Context) -> Result<Response> {
    if req.method() == Method::Options {
        return with_cors(Response::empty()?.with_status(204), "public, max-age=3600");
    }
    if req.method() != Method::Get && req.method() != Method::Head {
        return Response::error("Method Not Allowed", 405);
    }
    let path = req.path();
    match path.as_str() {
        "/index.json" => index_response(&req),
        "/pubkey" => pubkey_response(),
        "/health" => health_response(),
        "/" | "/index.html" => landing_response(),
        _ => Response::error("Not Found", 404),
    }
}

fn index_etag() -> &'static str {
    static ETAG: OnceLock<String> = OnceLock::new();
    ETAG.get_or_init(|| format!("\"{}\"", sha256_hex(INDEX_JSON.as_bytes())))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(64);
    for byte in digest {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

fn strip_weak_etag(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix("W/")
        .or_else(|| trimmed.strip_prefix("w/"))
        .map_or(trimmed, str::trim)
}

fn etag_matches(header_value: &str, current: &str) -> bool {
    let target = strip_weak_etag(current);
    header_value.split(',').any(|candidate| {
        let trimmed = candidate.trim();
        trimmed == "*" || strip_weak_etag(trimmed) == target
    })
}

fn index_response(req: &Request) -> Result<Response> {
    let etag = index_etag();
    if req
        .headers()
        .get("if-none-match")
        .ok()
        .flatten()
        .is_some_and(|value| etag_matches(&value, etag))
    {
        let mut resp = Response::empty()?.with_status(304);
        resp.headers_mut().set("etag", etag)?;
        return with_cors(resp, INDEX_CACHE_CONTROL);
    }
    let mut resp = json_response(INDEX_JSON, INDEX_CACHE_CONTROL)?;
    resp.headers_mut().set("etag", etag)?;
    Ok(resp)
}

fn json_response(body: &str, cache_control: &str) -> Result<Response> {
    let mut resp = Response::ok(body)?;
    resp.headers_mut()
        .set("content-type", "application/json; charset=utf-8")?;
    with_cors(resp, cache_control)
}

fn pubkey_response() -> Result<Response> {
    let parsed: RepoIndexView =
        serde_json::from_str(INDEX_JSON).map_err(|err| worker::Error::RustError(err.to_string()))?;
    let fp = fingerprint_from_hex(&parsed.repo.public_key);
    let body = serde_json::to_string_pretty(&json!({
        "name": parsed.repo.name,
        "owner": parsed.repo.owner,
        "url": parsed.repo.url,
        "public_key": parsed.repo.public_key,
        "fingerprint": fp,
    }))
    .map_err(|err| worker::Error::RustError(err.to_string()))?;
    json_response(&body, "public, max-age=300, s-maxage=3600")
}

fn health_response() -> Result<Response> {
    let parsed: RepoIndexView =
        serde_json::from_str(INDEX_JSON).map_err(|err| worker::Error::RustError(err.to_string()))?;
    let body = serde_json::to_string(&json!({
        "ok": true,
        "owner": parsed.repo.owner,
        "plugins": parsed.plugins.len(),
        "generated_at": parsed.generated_at,
    }))
    .map_err(|err| worker::Error::RustError(err.to_string()))?;
    json_response(&body, "public, max-age=30")
}

fn landing_response() -> Result<Response> {
    let parsed: RepoIndexView =
        serde_json::from_str(INDEX_JSON).map_err(|err| worker::Error::RustError(err.to_string()))?;
    let html = storefront::render(&parsed);
    let resp = Response::from_html(html)?;
    with_cors(resp.with_status(200), "public, max-age=60, s-maxage=300")
}

fn with_cors(mut resp: Response, cache_control: &str) -> Result<Response> {
    let headers: &mut Headers = resp.headers_mut();
    headers.set("access-control-allow-origin", "*")?;
    headers.set("access-control-allow-methods", "GET, HEAD, OPTIONS")?;
    headers.set("cache-control", cache_control)?;
    Ok(resp)
}

pub(crate) fn fingerprint_from_hex(pubkey_hex: &str) -> String {
    let Ok(bytes) = decode_hex(pubkey_hex.trim()) else {
        return String::new();
    };
    let digest = Sha256::digest(&bytes);
    let mut hex = String::with_capacity(32);
    for byte in &digest[..16] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02X}");
    }
    hex.as_bytes()
        .chunks(4)
        .filter_map(|chunk| std::str::from_utf8(chunk).ok())
        .collect::<Vec<_>>()
        .join(" ")
}

fn decode_hex(input: &str) -> std::result::Result<Vec<u8>, ()> {
    if !input.len().is_multiple_of(2) {
        return Err(());
    }
    let mut out = Vec::with_capacity(input.len() / 2);
    for pair in input.as_bytes().as_chunks::<2>().0 {
        let hi = nibble(pair[0])?;
        let lo = nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn nibble(ch: u8) -> std::result::Result<u8, ()> {
    match ch {
        b'0'..=b'9' => Ok(ch - b'0'),
        b'a'..=b'f' => Ok(ch - b'a' + 10),
        b'A'..=b'F' => Ok(ch - b'A' + 10),
        _ => Err(()),
    }
}

pub(crate) fn escape_html(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_etag_is_deterministic_sha256_and_matches_rfc_if_none_match() {
        let etag = index_etag();
        assert_eq!(etag, index_etag());
        assert_eq!(etag.len(), 66);
        assert!(etag.starts_with('"') && etag.ends_with('"'));
        assert!(etag_matches(etag, etag));
        assert!(etag_matches(&format!("W/{etag}"), etag));
        assert!(etag_matches(&format!("\"other\", {etag}"), etag));
        assert!(etag_matches("*", etag));
        assert!(!etag_matches("\"different\"", etag));
    }
}
