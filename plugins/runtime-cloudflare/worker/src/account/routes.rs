use super::{
    DENIED, Db, Failure, INVALID, Result, STORAGE,
    devices::secret_matches,
    edge,
    enrollment::{Challenge, Enroll},
    index::Update,
    sync::full_sync,
    watch,
};
use futures_util::StreamExt;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use worker::{Env, Request, Response, State};

fn atomic(state: &State, work: impl FnOnce(Db) -> Result<Value> + 'static) -> Result<Value> {
    let db = Db(state.storage().sql());
    let transaction = Closure::once(move || {
        work(db)
            .map(|v| v.to_string())
            .map_err(|failure| JsValue::from(failure.0))
    });
    let storage = state.as_raw().storage().map_err(|_| STORAGE)?;
    let method = js_sys::Reflect::get(&storage, &"transactionSync".into()).map_err(|_| STORAGE)?;
    let function = method.dyn_into::<js_sys::Function>().map_err(|_| STORAGE)?;
    let result = function
        .call1(&storage, transaction.as_ref())
        .map_err(|err| match err.as_f64() {
            Some(400.0) => INVALID,
            Some(401.0) => DENIED,
            Some(409.0) => Failure(409, "hydrate_required"),
            _ => STORAGE,
        })?;
    serde_json::from_str(&result.as_string().ok_or(STORAGE)?).map_err(|_| STORAGE)
}

async fn body<T: DeserializeOwned>(req: &mut Request, limit: usize) -> Result<T> {
    let mut data = Vec::new();
    let mut stream = req.stream().map_err(|_| INVALID)?;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| INVALID)?;
        if data.len() + chunk.len() > limit {
            return Err(Failure(413, "payload_too_large"));
        }
        data.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&data).map_err(|_| INVALID)
}

async fn challenge(env: &Env, key: String) -> Result<Challenge> {
    let bucket = env.bucket("NACHO_STORAGE").map_err(|_| DENIED)?;
    let obj = bucket
        .get(&key)
        .execute()
        .await
        .map_err(|_| STORAGE)?
        .ok_or(DENIED)?;
    bucket.delete(key).await.map_err(|_| STORAGE)?;
    if obj.size() > 4096 {
        return Err(DENIED);
    }
    let bytes = obj
        .body()
        .ok_or(DENIED)?
        .bytes()
        .await
        .map_err(|_| STORAGE)?;
    serde_json::from_slice(&bytes).map_err(|_| DENIED)
}

async fn enroll(state: &State, env: &Env, req: &mut Request) -> Result<Value> {
    let input: Enroll = body(req, 8192).await?;
    let proof = match input.challenge_key()? {
        Some(key) => Some(challenge(env, key).await?),
        None => None,
    };
    let bootstrap = if env.bucket("NACHO_STORAGE").is_err() {
        env.secret("NACHO_BOOTSTRAP_TOKEN")
            .ok()
            .map(|s| s.to_string())
    } else {
        None
    };
    atomic(state, move |db| {
        db.enroll(input, proof, bootstrap.as_deref(), edge::now())
    })
}

async fn summary(env: &Env, db: &Db, mut value: Value) -> Result<Value> {
    let count = db.thread_count()?;
    let fetch = crate::sandbox_cf::pool_request::<_, Value>(
        env,
        "https://nacho.internal/internal/setup",
        &(),
    );
    let setup = crate::deadline::within(3000, fetch)
        .await
        .and_then(|result| result.ok())
        .unwrap_or_default();
    value["summary"] = json!({"thread_count":count,"boat_ready":setup["boat_ready"]==true,
        "signed_in_harnesses":setup["signed_in_harnesses"].as_array().cloned().unwrap_or_default()});
    Ok(value)
}

fn query(req: &Request, key: &str) -> Result<Option<String>> {
    Ok(req
        .url()
        .map_err(|_| INVALID)?
        .query_pairs()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned()))
}

fn upsert(state: &State, update: Update) -> Result<Value> {
    let sid = update.thread.session_id.clone();
    let running = update.running;
    let result = atomic(state, move |db| {
        let now = edge::now();
        db.prune(now)?;
        let before = db.rev()?;
        if let Some(running) = running {
            db.set_active(&update.thread.session_id, running, now)?;
        }
        let applied = db.upsert(update.thread, Some((update.body, update.has_meta)))?;
        let rev = db.rev()?;
        Ok(json!({"applied":applied, "rev":rev, "changed":before != rev}))
    })?;
    if result["changed"] == true {
        watch::broadcast(
            state,
            json!({
                "type":"changed","rev":result["rev"],"session_id":sid,"running":running
            }),
            None,
        );
    }
    Ok(result)
}

async fn push(state: &State, req: &mut Request, device: Option<String>) -> Result<Value> {
    let input = body(req, 1_048_576).await?;
    let sender = device.clone();
    let result = atomic(state, move |db| {
        db.prune(edge::now())?;
        db.push(input, device.as_deref())
    })?;
    if result["applied_config"] != 0 || result["applied_threads"] != 0 {
        watch::broadcast(
            state,
            json!({"type":"changed","rev":result["rev"]}),
            sender.as_deref(),
        );
    }
    Ok(result)
}

pub(super) fn resolve_device(
    db: &Db,
    req: &Request,
    allow_legacy: Option<&Env>,
) -> Result<Option<String>> {
    if let Some(id) = req.headers().get(edge::DEVICE).map_err(|_| DENIED)? {
        db.active(&id)?;
        return Ok(Some(id));
    }
    let token = edge::bearer(req).unwrap_or_default();
    if token.starts_with("ndev_") {
        let verified = db.verify(&token, edge::now())?;
        let id = verified["device_id"]
            .as_str()
            .filter(|_| verified["valid"] == true)
            .ok_or(DENIED)?;
        return Ok(Some(id.to_owned()));
    }
    if let Some(env) = allow_legacy
        && secret_matches(&token, edge::legacy(env).as_deref())
    {
        return Ok(None);
    }
    Err(DENIED)
}

async fn handle(state: &State, env: &Env, req: &mut Request) -> Result<Value> {
    let db = Db(state.storage().sql());
    let method = req.method();
    let path = req.path();
    let route = (method.as_ref(), path.as_str());
    match route {
        ("POST", "/internal/auth/verify") => {
            return db.verify(&edge::bearer(req).unwrap_or_default(), edge::now());
        }
        ("POST", "/internal/threads/upsert") => {
            return upsert(state, body(req, 65_536).await?);
        }
        ("POST", "/internal/threads/heartbeat") => {
            let input: Value = body(req, 4096).await?;
            db.renew_active(input["session_id"].as_str().ok_or(INVALID)?, edge::now())?;
            return Ok(json!({"ok":true}));
        }
        ("POST", "/sync/enroll") => return summary(env, &db, enroll(state, env, req).await?).await,
        _ => {}
    }
    let device = resolve_device(&db, req, Some(env))?;
    match route {
        ("GET", "/sync/changes") => {
            let after = query(req, "after_rev")?
                .unwrap_or_else(|| "0".into())
                .parse()
                .map_err(|_| INVALID)?;
            let changes = db.changes(after, device.as_deref(), edge::now())?;
            if full_sync(after) {
                summary(env, &db, changes).await
            } else {
                Ok(changes)
            }
        }
        ("POST", "/sync/push") => push(state, req, device).await,
        ("POST", "/sync/pair-code") => db.pair_code(edge::now()),
        ("GET", "/sync/devices") => db.devices(device.as_deref()),
        ("POST", "/sync/devices/revoke") => {
            let input: Value = body(req, 4096).await?;
            if let Some(id) = device {
                db.active(&id)?;
            }
            let id = input["device_id"].as_str().ok_or(INVALID)?;
            let result = db.revoke(id, edge::now())?;
            watch::revoke(state, id);
            Ok(result)
        }
        ("GET", "/sync/search") => db.search(&query(req, "q")?.unwrap_or_default()),
        _ => Err(Failure(404, "not_found")),
    }
}

pub(crate) async fn dispatch(
    state: &State,
    env: &Env,
    req: &mut Request,
    ready: &std::cell::Cell<bool>,
) -> worker::Result<Response> {
    let result = async {
        if !ready.get() {
            Db(state.storage().sql()).initialize()?;
            ready.set(true);
        }
        if req.method() == worker::Method::Get && req.path() == "/sync/watch" {
            return watch::open(state, req);
        }
        let value = handle(state, env, req).await?;
        Response::from_json(&value).map_err(|_| STORAGE)
    }
    .await;
    let mut response = match result {
        Ok(response) if response.status_code() == 101 => return Ok(response),
        Ok(response) => response,
        Err(Failure(status, error)) => {
            Response::from_json(&json!({"error":error}))?.with_status(status)
        }
    };
    response.headers_mut().set("cache-control", "no-store")?;
    Ok(response)
}
