use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use nacho_contracts::marketplace::PluginPackage;
use serde::Deserialize;
use serde::Serialize;
use sha2::{Digest, Sha256};
use worker::{Env, Response};

use crate::Failure;

const PUBLISH_TOKEN: &str = "PUBLISH_TOKEN";
const BEARER: &str = "Bearer ";
const BEARER_LOWER: &str = "bearer ";
const ORIGIN_ANY: &str = "*";
const PREFLIGHT_METHODS: &str = "GET, POST, DELETE, OPTIONS";
const PREFLIGHT_HEADERS: &str = "Content-Type, Authorization";

#[derive(Deserialize)]
struct PublishBody {
    package: PluginPackage,
    #[serde(default)]
    wasm_base64: Option<String>,
}

pub fn preflight_response() -> worker::Result<Response> {
    let mut response = Response::empty()?.with_status(204);
    let headers = response.headers_mut();
    headers.set("access-control-allow-origin", ORIGIN_ANY)?;
    headers.set("access-control-allow-methods", PREFLIGHT_METHODS)?;
    headers.set("access-control-allow-headers", PREFLIGHT_HEADERS)?;
    Ok(response)
}

pub fn with_cors(mut response: Response) -> Response {
    let _ = response
        .headers_mut()
        .set("access-control-allow-origin", ORIGIN_ANY);
    response
}

pub fn failure_response(failure: &Failure) -> worker::Result<Response> {
    let payload = serde_json::json!({ "ok": false, "error": failure.message() });
    let response = Response::from_json(&payload)?;
    Ok(with_cors(response.with_status(failure.status())))
}

pub fn json_response<T: Serialize>(value: &T, status: u16) -> Result<Response, Failure> {
    let response = Response::from_json(value)
        .map_err(|error| Failure::new(500, format!("serialize: {error}")))?;
    Ok(response.with_status(status))
}

pub fn publish_token(env: &Env) -> Option<String> {
    let secret = env.secret(PUBLISH_TOKEN).ok()?;
    let token = secret.to_string();
    if token.is_empty() { None } else { Some(token) }
}

pub fn bearer_token(value: &str) -> Option<&str> {
    value
        .strip_prefix(BEARER)
        .or_else(|| value.strip_prefix(BEARER_LOWER))
        .map(str::trim)
}

pub fn decode_base64(text: &str) -> Result<Vec<u8>, Failure> {
    STANDARD
        .decode(text.trim())
        .map_err(|error| Failure::bad_request(format!("invalid_base64: {error}")))
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

pub fn parse_publish(body: &str) -> Result<(PluginPackage, Option<String>), Failure> {
    let value: serde_json::Value = serde_json::from_str(body).map_err(invalid_json)?;
    if value.get("package").is_some() {
        let parsed: PublishBody = serde_json::from_value(value).map_err(invalid_json)?;
        return Ok((parsed.package, parsed.wasm_base64));
    }
    let package: PluginPackage = serde_json::from_value(value).map_err(invalid_json)?;
    Ok((package, None))
}

pub fn validate_package(package: &PluginPackage) -> Result<(), Failure> {
    if package.id.is_empty() {
        return Err(Failure::bad_request("missing_id"));
    }
    if package.version.is_empty() {
        return Err(Failure::bad_request("missing_version"));
    }
    if package.sha256.is_empty() {
        return Err(Failure::bad_request("missing_sha256"));
    }
    Ok(())
}

pub fn wasm_path(path: &str) -> Option<(String, String)> {
    let rest = path.strip_prefix("/packages/")?;
    let (id, tail) = rest.split_once('/')?;
    let version = tail.strip_suffix(".wasm")?;
    if id.is_empty() || version.is_empty() || version.contains('/') {
        return None;
    }
    Some((id.to_owned(), version.to_owned()))
}

pub fn package_id(path: &str) -> Option<&str> {
    let rest = path.strip_prefix("/packages/")?;
    if rest.is_empty() || rest.contains('/') {
        return None;
    }
    Some(rest)
}

fn invalid_json(error: serde_json::Error) -> Failure {
    Failure::bad_request(format!("invalid_json: {error}"))
}
