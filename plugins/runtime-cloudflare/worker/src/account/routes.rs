use super::{
    DENIED, Db, Failure, INVALID, Result, STORAGE, edge,
    enrollment::{CHALLENGE_TTL_MS, Challenge, Enroll, IssueChallenge},
    index::Update,
    plugins, relay,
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
            Some(413.0) => Failure(413, "payload_too_large"),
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

async fn issue_challenge(env: &Env, req: &mut Request) -> Result<Value> {
    let input: IssueChallenge = body(req, 4096).await?;
    let key = input.validate()?;
    let bucket = env
        .bucket("NACHO_STORAGE")
        .map_err(|_| Failure(409, "no_r2"))?;
    let expires_at_ms = edge::now() + CHALLENGE_TTL_MS;
    let payload =
        json!({"nonce_sha256": input.nonce_sha256, "expires_at_ms": expires_at_ms}).to_string();
    bucket
        .put(&key, payload)
        .execute()
        .await
        .map_err(|_| STORAGE)?
        .ok_or(STORAGE)?;
    Ok(json!({"ok": true, "expires_at_ms": expires_at_ms}))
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

async fn agents_md(state: &State, req: &mut Request) -> Result<Value> {
    let input = body(req, 1_048_576).await?;
    let result = atomic(state, move |db| db.agents_md(input, edge::now()))?;
    if let Some(rev) = result.get("rev") {
        watch::broadcast(state, json!({"type":"changed","rev":rev}), None);
    }
    Ok(result)
}

fn upsert(state: &State, update: Update) -> Result<Value> {
    let sid = update.thread.session_id.clone();
    let root_sid = sid.clone();
    let running = update.running;
    let deleted = update.thread.deleted;
    let result = atomic(state, move |db| {
        let now = edge::now();
        db.prune(now)?;
        let before = db.rev()?;
        if let Some(running) = running {
            db.set_active(&update.thread.session_id, running, now)?;
        }
        let applied = db.upsert(update.thread, Some((update.body, update.has_meta)))?;
        let removed_root = if deleted {
            db.delete_decision_root(&root_sid)?
        } else {
            false
        };
        let rev = db.rev()?;
        Ok(json!({"applied":applied, "rev":rev, "changed":before != rev, "removed_root":removed_root}))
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
    if result["removed_root"] == true {
        watch::broadcast(
            state,
            json!({"type":"decisions_changed","root_session_id":sid,"deleted":true,"has_pending":false}),
            None,
        );
    }
    Ok(result)
}

fn decision_publish(state: &State, input: Value, zone: &str) -> Result<Value> {
    let root = super::decisions::parse_root(&input)?;
    let revision = super::decisions::parse_revision(&input)?;
    let has_pending = super::decisions::parse_has_pending(&input)?;
    let changed = {
        let db = Db(state.storage().sql());
        db.publish_decision_root((root, zone), revision, has_pending, edge::now())?
    };
    if changed {
        watch::broadcast(
            state,
            json!({
                "type":"decisions_changed","root_session_id":root,"revision":revision,
                "has_pending":has_pending,"deleted":false
            }),
            None,
        );
    }
    Ok(json!({"ok": true, "changed": changed}))
}

fn decision_delete(state: &State, input: Value) -> Result<Value> {
    let root = super::decisions::parse_root(&input)?;
    let removed = {
        let db = Db(state.storage().sql());
        db.delete_decision_root(root)?
    };
    if removed {
        watch::broadcast(
            state,
            json!({"type":"decisions_changed","root_session_id":root,"deleted":true,"has_pending":false}),
            None,
        );
    }
    Ok(json!({"ok": true, "removed": removed}))
}

async fn push(state: &State, req: &mut Request, device: String) -> Result<Value> {
    let input = body(req, 1_048_576).await?;
    let sender = device.clone();
    let result = atomic(state, move |db| {
        db.prune(edge::now())?;
        db.push(input, &device)
    })?;
    if result["applied_config"] != 0 || result["applied_threads"] != 0 {
        watch::broadcast(
            state,
            json!({"type":"changed","rev":result["rev"]}),
            Some(&sender),
        );
    }
    Ok(result)
}

pub(super) fn resolve_device(db: &Db, req: &Request) -> Result<String> {
    if let Some(id) = req.headers().get(edge::DEVICE).map_err(|_| DENIED)? {
        db.active(&id)?;
        return Ok(id);
    }
    let token = edge::bearer(req).unwrap_or_default();
    let verified = db.verify(&token, edge::now())?;
    verified["device_id"]
        .as_str()
        .filter(|_| verified["valid"] == true)
        .map(str::to_owned)
        .ok_or(DENIED)
}

fn internal_notify(state: &State, method: &str, path: &str) -> Option<Value> {
    let frame = match (method, path) {
        ("POST", "/internal/pool/notify") => json!({"type":"pool_changed"}),
        ("POST","/internal/notify/channels-updated")=>json!({"type":nacho_contracts::topics::CHANNELS_UPDATED}),
        ("POST", "/internal/notify/github-settings") => {
            json!({"type":"settings_changed","integration":"github"})
        }
        _ => return None,
    };
    watch::broadcast(state, frame, None);
    Some(json!({"ok": true}))
}

fn change_plugins(
    state: &State,
    work: impl FnOnce(Db) -> Result<Value> + 'static,
) -> Result<Value> {
    let result = atomic(state, work)?;
    if result["conflict"] == true {
        return Err(plugins::CONFLICT);
    }
    watch::broadcast(
        state,
        json!({"type":"plugins_changed","rev":result["rev"]}),
        None,
    );
    relay::notify_plugins(state);
    Ok(result)
}

struct Route<'a> {
    state: &'a State,
    env: &'a Env,
    db: &'a Db,
    req: &'a mut Request,
}

impl Route<'_> {
    async fn zone_in_use(&mut self)->Result<Value>{
        let v:Value=body(self.req,128).await?;
        let id=v["zone_id"].as_str().ok_or(INVALID)?;
        let rows=self.db.rows("SELECT 1 FROM threads WHERE zone_id=? AND archived=0 AND deleted=0 LIMIT 1",vec![id.into()])?;
        Ok(json!({"in_use":!rows.is_empty()}))
    }

    async fn plugins(&mut self, method: &str, path: &str) -> Result<Value> {
        let internal = self
            .req
            .headers()
            .get(crate::github_authority::internal::INTERNAL_HEADER)
            .ok()
            .flatten();
        if internal.as_deref() != Some("1") {
            return Err(Failure(404, "not_found"));
        }
        let now = edge::now();
        match (method, path) {
            ("GET", "plugins") => {
                let known = query(self.req, "rev")?
                    .map(|rev| rev.parse().map_err(|_| INVALID))
                    .transpose()?;
                self.db.plugins(known)
            }
            ("POST", "plugins/upsert") => {
                let input = body(self.req, 1_048_576).await?;
                change_plugins(self.state, move |db| db.upsert_plugins(input, now))
            }
            ("POST", "plugins/enabled") => {
                let input = body(self.req, 4096).await?;
                change_plugins(self.state, move |db| db.toggle_plugin(input, now))
            }
            ("POST", "plugins/remove") => {
                let input = body(self.req, 4096).await?;
                change_plugins(self.state, move |db| db.remove_plugin(input))
            }
            _ => Err(Failure(404, "not_found")),
        }
    }

    async fn threads(&mut self, path: &str) -> Result<Value> {
        let zones =
            crate::worker_app::inbound::accessible(self.env, self.req, "orchestration.read")
                .await
                .map_err(|_| DENIED)?;
        let input: Value = body(self.req, 4096).await?;
        if path.ends_with("/get") {
            return self
                .db
                .get_thread(input["session_id"].as_str().ok_or(INVALID)?, Some(&zones));
        }
        let limit = input["limit"].as_u64().map_or(
            nacho_orchestration::limits::LIST_THREADS_DEFAULT_LIMIT,
            |n| n as usize,
        );
        self.db.list_threads(
            input["query"].as_str(),
            limit,
            input["include_subagents"] == true,
            Some(&zones),
        )
    }
    async fn heartbeat(&mut self, zone: &str) -> Result<Value> {
        let input: Value = body(self.req, 4096).await?;
        let id = input["session_id"].as_str().ok_or(INVALID)?;
        if self.db.get_thread(id, Some(&[zone.to_owned()]))?["thread"].is_null() {
            return Err(INVALID);
        }
        self.db.renew_active(id, edge::now())?;
        Ok(json!({"ok":true}))
    }

    fn zone(&self) -> String {
        self.req
            .headers()
            .get(crate::worker_app::CALLER_ZONE_HEADER)
            .ok()
            .flatten()
            .unwrap_or_default()
    }
    async fn internal(&mut self, method: &str, path: &str) -> Option<Result<Value>> {
        if let Some(value) = internal_notify(self.state, method, path) {
            return Some(Ok(value));
        }
        if let Some(path) = path.strip_prefix("/sync/internal/") {
            return Some(self.plugins(method, path).await);
        }
        let db = self.db;
        let zone = self.zone();
        match (method, path) {
            ("POST","/internal/zone-in-use")=>Some(self.zone_in_use().await),
            ("POST", "/internal/output-retention") => Some(db.output_retention()),
            ("POST", "/internal/auth/verify") => Some(
                db.verify(&edge::bearer(self.req).unwrap_or_default(), edge::now()),
            ),
            ("POST", "/internal/threads/upsert") => {
                Some(body(self.req, 65_536).await.and_then(|input: Update| {
                    if input.thread.zone_id != zone
                        || self
                            .req
                            .headers()
                            .get(crate::worker_app::CALLER_SESSION_HEADER)
                            .map_err(|_| INVALID)?
                            .as_deref()
                            != Some(&input.thread.session_id)
                    {
                        return Err(INVALID);
                    }
                    upsert(self.state, input)
                }))
            }
            ("POST", crate::storage_overlay::AGENTS_MD_PATH) => {
                Some(agents_md(self.state, self.req).await)
            }
            ("POST", "/internal/threads/list" | "/internal/threads/get") => {
                Some(self.threads(path).await)
            }
            ("POST", "/internal/thread-routing") => {
                Some(body(self.req, 4096).await.and_then(|input: Value| {
                    db.routing(input["session_id"].as_str().ok_or(INVALID)?)
                }))
            }
            ("POST", "/internal/threads/heartbeat") => Some(self.heartbeat(&zone).await),
            ("POST", "/internal/decisions/publish") => Some(
                body(self.req, 4096)
                    .await
                    .and_then(|input: Value| decision_publish(self.state, input, &zone)),
            ),
            ("POST", "/internal/decisions/delete") => Some(
                body(self.req, 4096)
                    .await
                    .and_then(|input: Value| decision_delete(self.state, input)),
            ),
            ("GET", "/internal/providers/config") => Some(db.provider_config()),
            ("POST", "/sync/enroll") => Some(self.enroll().await),
            _ => None,
        }
    }

    async fn enroll(&mut self) -> Result<Value> {
        let enrolled = enroll(self.state, self.env, self.req).await?;
        summary(self.env, self.db, enrolled).await
    }

    async fn device(&mut self, method: &str, path: &str) -> Result<Value> {
        let db = self.db;
        let device = resolve_device(db, self.req)?;
        match (method, path) {
            ("POST", "/sync/enroll/challenge") => issue_challenge(self.env, self.req).await,
            ("GET", "/sync/decision-roots") => {
                let after = query(self.req, "after")?.unwrap_or_default();
                let limit = query(self.req, "limit")?
                    .map(|value| value.parse::<usize>().map_err(|_| INVALID))
                    .transpose()?;
                db.decision_roots_page(&after, limit, None)
            }
            ("GET", "/sync/changes") => {
                let after = query(self.req, "after_rev")?
                    .unwrap_or_else(|| "0".into())
                    .parse()
                    .map_err(|_| INVALID)?;
                let changes = db.changes(after, &device, edge::now(), None)?;
                if full_sync(after) {
                    summary(self.env, db, changes).await
                } else {
                    Ok(changes)
                }
            }
            ("POST", "/sync/push") => push(self.state, self.req, device).await,
            ("GET", "/sync/devices") => db.devices(&device),
            ("POST", "/sync/devices/revoke") => {
                let input: Value = body(self.req, 4096).await?;
                db.active(&device)?;
                let id = input["device_id"].as_str().ok_or(INVALID)?;
                let result = db.revoke(id, edge::now())?;
                watch::revoke(self.state, id);
                Ok(result)
            }
            ("GET", "/sync/search") => db.search(&query(self.req, "q")?.unwrap_or_default(), None),
            _ => Err(Failure(404, "not_found")),
        }
    }
}

async fn handle(state: &State, env: &Env, req: &mut Request) -> Result<Value> {
    let db = Db(state.storage().sql());
    let method = req.method();
    let path = req.path();
    let mut route = Route {
        state,
        env,
        db: &db,
        req,
    };
    if let Some(value) = route.internal(method.as_ref(), path.as_str()).await {
        return value;
    }
    route.device(method.as_ref(), path.as_str()).await
}

async fn respond(state: &State, env: &Env, req: &mut Request) -> Result<Response> {
    let path = req.path();
    let get = req.method() == worker::Method::Get;
    match path.as_str() {
        "/sync/watch" if get => watch::open(state, req),
        relay::SOCKET_PATH if get => relay::open(state, req),
        path if get && path.starts_with(relay::ARTIFACT_PREFIX) => {
            relay::download_plugin(state, env, req, path).await
        }
        path if path.starts_with(crate::plugin_proxy::RELAY_PREFIX) => {
            relay::internal(state, req).await
        }
        _ => {
            let value = handle(state, env, req).await?;
            Response::from_json(&value).map_err(|_| STORAGE)
        }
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
        respond(state, env, req).await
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
