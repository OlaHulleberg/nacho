use super::devices::{equal, hash, secret_matches};
use serde_json::{Value, json};
use std::cell::RefCell;
use worker::{Env, Method, Request, RequestInit, Response, Result};

pub(crate) const OBJECT: &str = "account-v1";
pub(crate) const DEVICE: &str = "x-nacho-device-id";

#[derive(Default)]
struct Cache {
    generation: u64,
    entries: Vec<(String, String, i64)>,
}

thread_local! {
    static CACHE: RefCell<Cache> = RefCell::default();
}

pub(crate) fn invalidate() {
    CACHE.with_borrow_mut(|cache| {
        cache.entries.clear();
        cache.generation += 1;
    });
}

pub(super) fn now() -> i64 {
    js_sys::Date::now() as i64
}

pub(super) fn bearer(req: &Request) -> Option<String> {
    req.headers()
        .get("authorization")
        .ok()
        .flatten()?
        .strip_prefix("Bearer ")
        .map(str::to_owned)
}

pub(crate) fn legacy(env: &Env) -> Option<String> {
    env.secret("NACHO_API_TOKEN")
        .ok()
        .map(|s| s.to_string())
        .filter(|s| !s.trim().is_empty())
}

pub(super) async fn internal(
    env: &Env,
    path: &str,
    token: Option<&str>,
    body: &Value,
) -> Result<Value> {
    let ns = env.durable_object("NACHO_SESSION")?;
    let stub = ns.id_from_name(OBJECT)?.get_stub()?;
    let mut init = RequestInit::new();
    init.with_method(Method::Post);
    if let Some(token) = token {
        init.headers
            .set("authorization", &format!("Bearer {token}"))?;
    }
    init.headers.set("content-type", "application/json")?;
    init.with_body(Some(body.to_string().into()));
    let req = Request::new_with_init(&format!("https://nacho.internal{path}"), &init)?;
    let mut response = stub.fetch_with_request(req).await?;
    response.json().await
}

fn lookup_cached(token: &str, start: i64) -> (u64, String, Option<String>) {
    let digest = hash(token);
    let (generation, hit) = CACHE.with_borrow_mut(|cache| {
        cache.entries.retain(|(_, _, expiry)| *expiry > start);
        let hit = cache.entries.iter().find(|(key, _, _)| equal(key, &digest));
        (cache.generation, hit.map(|(_, id, _)| id.clone()))
    });
    (generation, digest, hit)
}

async fn verify(env: &Env, token: &str) -> Result<Option<String>> {
    let start = now();
    let (generation, digest, hit) = lookup_cached(token, start);
    if hit.is_some() {
        return Ok(hit);
    }
    let result = internal(env, "/internal/auth/verify", Some(token), &Value::Null).await?;
    let Some(id) = result["device_id"]
        .as_str()
        .filter(|_| result["valid"] == true)
    else {
        return Ok(None);
    };
    Ok(CACHE.with_borrow_mut(|cache| {
        if cache.generation != generation {
            return None;
        }
        if cache.entries.len() >= 128 {
            cache.entries.remove(0);
        }
        cache.entries.push((digest, id.to_owned(), start + 15_000));
        Some(id.to_owned())
    }))
}

pub(crate) async fn authorize(
    req: &mut Request,
    env: &Env,
    path: &str,
) -> Result<Option<Response>> {
    req.headers_mut()?.delete(DEVICE)?;
    if req.method() == Method::Post && path == "/sync/enroll" {
        return Ok(None);
    }
    let expected = legacy(env);
    let token = bearer(req).unwrap_or_default();
    if secret_matches(&token, expected.as_deref()) {
        return Ok(None);
    }
    if token.starts_with("ndev_") {
        if path.starts_with("/sync/") {
            if let (_, _, Some(id)) = lookup_cached(&token, now()) {
                req.headers_mut()?.set(DEVICE, &id)?;
            }
            return Ok(None);
        }
        if let Some(id) = verify(env, &token).await? {
            req.headers_mut()?.set(DEVICE, &id)?;
            return Ok(None);
        }
    } else if req.method() == Method::Post && crate::mcp_cf::is_mcp_path(path) {
        return Ok(None);
    }
    let (status, reason) = if expected.is_none() && !token.starts_with("ndev_") {
        (503, "auth_unconfigured")
    } else {
        (401, "unauthorized")
    };
    Ok(Some(
        Response::from_json(&json!({"error":reason}))?.with_status(status),
    ))
}
