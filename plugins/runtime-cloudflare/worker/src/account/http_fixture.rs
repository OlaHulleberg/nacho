mod db;
mod decisions;
mod devices;
mod enrollment;
mod index;
mod sync;
mod tests;
mod threads;
include!("shared.rs");

use axum::{
    Json,
    body::Bytes,
    extract::State,
    http::{HeaderMap, Method, StatusCode, Uri},
};
use serde_json::json;
use std::sync::{Arc, Mutex};

fn equal_bytes(left: &[u8], right: &[u8]) -> bool {
    left == right
}

pub struct Fixture {
    db: Db,
    pub challenge: Option<(String, Value)>,
    pub requests: Vec<String>,
}

impl Fixture {
    pub fn new() -> Self {
        Self {
            db: Db::memory(),
            challenge: None,
            requests: Vec::new(),
        }
    }

    fn enroll(&mut self, body: Value) -> Result<Value> {
        let req: enrollment::Enroll = serde_json::from_value(body).map_err(|_| INVALID)?;
        let key = req.challenge_key()?;
        let proof = self
            .challenge
            .take()
            .filter(|(id, _)| Some(id) == key.as_ref())
            .map(|(_, v)| serde_json::from_value(v).unwrap());
        self.summary(self.db.enroll(req, proof, None, 1)?)
    }

    fn summary(&self, mut device: Value) -> Result<Value> {
        device["summary"] = json!({"thread_count":self.db.thread_count()?,"boat_ready":false,"signed_in_harnesses":[]});
        Ok(device)
    }

    fn handle(&mut self, method: Method, uri: Uri, token: &str, body: Value) -> Result<Value> {
        self.requests.push(uri.to_string());
        if uri.path() == "/sync/enroll" {
            return self.enroll(body);
        }
        let verified = self.db.verify(token, 2)?;
        let id = verified["device_id"].as_str().ok_or(DENIED)?;
        let arg = uri
            .query()
            .and_then(|s| s.split_once('='))
            .map_or("", |(_, v)| v);
        match uri.path() {
            "/health" => Ok(
                json!({"ok":true,"worker_api":6,"capabilities":["account_sync_v1","pairing_challenge_v1"]}),
            ),
            "/sync/enroll/challenge" if method == Method::POST => {
                let input: enrollment::IssueChallenge =
                    serde_json::from_value(body).map_err(|_| INVALID)?;
                let key = input.validate()?;
                let expires_at_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_err(|_| STORAGE)?
                    .as_millis() as i64
                    + enrollment::CHALLENGE_TTL_MS;
                self.challenge = Some((
                    key,
                    json!({"nonce_sha256":input.nonce_sha256,"expires_at_ms":expires_at_ms}),
                ));
                Ok(json!({"ok":true,"expires_at_ms":expires_at_ms}))
            }
            "/sync/changes" => {
                self.summary(self.db.changes(arg.parse().map_err(|_| INVALID)?, id, 2)?)
            }
            "/sync/push" => self
                .db
                .push(serde_json::from_value(body).map_err(|_| INVALID)?, id),
            "/sync/devices" => self.db.devices(id),
            "/sync/devices/revoke" => self
                .db
                .revoke(body["device_id"].as_str().ok_or(INVALID)?, 3),
            "/sync/search" => self.db.search(arg),
            "/sync/decision-roots" => self.db.decision_roots_page("", None),
            "/sessions/s/events" => Ok(
                json!({"events":[{"session_id":"s","seq":1,"kind":"user_message","payload":{"content":"hello"}}]}),
            ),
            _ => Err(INVALID),
        }
    }
}

pub async fn serve(
    State(state): State<Arc<Mutex<Fixture>>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> (StatusCode, Json<Value>) {
    let token = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or_default();
    let input = serde_json::from_slice(&body).unwrap_or_default();
    match state.lock().unwrap().handle(method, uri, token, input) {
        Ok(value) => (StatusCode::OK, Json(value)),
        Err(Failure(status, error)) => (
            StatusCode::from_u16(status).unwrap(),
            Json(json!({"error":error})),
        ),
    }
}
