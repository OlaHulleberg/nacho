#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, VecDeque};
use std::pin::pin;
use std::sync::Mutex;
use std::task::{Context, Poll, Waker};

use nacho_contracts::github::GithubAuthorityApiReq;
use nacho_contracts::http::HttpResponse;
use nacho_contracts::services;
use serde_json::{Value, json};

use super::db::Db;
use super::host::{AuthorityHost, HostError, HostFuture};
use super::service;

mod api;
mod hooks;

struct FakeHost {
    requests: Mutex<Vec<Value>>,
    responses: Mutex<VecDeque<HttpResponse>>,
    emitted: Mutex<Vec<String>>,
}

impl FakeHost {
    fn new() -> Self {
        Self {
            requests: Mutex::new(Vec::new()),
            responses: Mutex::new(VecDeque::new()),
            emitted: Mutex::new(Vec::new()),
        }
    }

    fn enqueue(&self, status: u16, body: Value) {
        self.enqueue_response(status, BTreeMap::new(), body.to_string());
    }

    fn enqueue_response(&self, status: u16, headers: BTreeMap<String, String>, body: String) {
        self.responses.lock().unwrap().push_back(HttpResponse { status, headers, body });
    }

    fn handle(&self, service_name: &str, method: &str, input: Value) -> Result<Value, HostError> {
        if service_name != services::HTTP || method != "request_no_redirect" {
            return Err(HostError::new("unexpected", format!("{service_name}.{method}")));
        }
        let hook_url = input["body"]
            .as_str()
            .and_then(|body| serde_json::from_str::<Value>(body).ok())
            .map(|body| body["config"]["url"].clone());
        self.requests.lock().unwrap().push(input);
        let mut response = self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| HttpResponse {
                status: 500,
                headers: BTreeMap::new(),
                body: "{}".to_owned(),
            });
        if response.body == r#""echo-hook""# {
            response.body = json!({"id":123,"config":{"url":hook_url}}).to_string();
        }
        serde_json::to_value(response).map_err(|_| HostError::new("encode", "encode"))
    }
}

impl AuthorityHost for FakeHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        let result = self.handle(service, method, input);
        Box::pin(std::future::ready(result))
    }

    fn emit<'a>(&'a self, topic: &'a str, _data: Value) -> HostFuture<'a, Result<(), HostError>> {
        self.emitted.lock().unwrap().push(topic.to_owned());
        Box::pin(std::future::ready(Ok(())))
    }
}

fn block_on<F: std::future::Future>(future: F) -> F::Output {
    let mut future = pin!(future);
    let mut cx = Context::from_waker(Waker::noop());
    match future.as_mut().poll(&mut cx) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("unexpected pending future"),
    }
}

fn db() -> Db {
    let db = Db(Mutex::new(rusqlite::Connection::open_in_memory().unwrap()));
    db.initialize().unwrap();
    db
}

fn connect_payload(generation: u64, revision: u64) -> Value {
    json!({
        "action": "connect",
        "payload": {
            "token": "ghp_test_secret",
            "auth_mode": "token",
            "expected_generation": generation,
            "expected_policy_revision": revision
        }
    })
}

#[test]
fn connect_rejects_custom_bases_cli_mode_and_redirects() {
    let host = FakeHost::new();
    let db = db();
    for payload in [
        json!({"action":"connect","payload":{"token":"tok","api_base":"https://evil.example","expected_generation":0,"expected_policy_revision":0}}),
        json!({"action":"connect","payload":{"token":"tok","api_base":"http://api.github.com","expected_generation":0,"expected_policy_revision":0}}),
        json!({"action":"connect","payload":{"token":"tok","auth_mode":"gh_cli","expected_generation":0,"expected_policy_revision":0}}),
        json!({"action":"connect","payload":{"token":"ghp_tok","app_id":"1","installation_id":"2","expected_generation":0,"expected_policy_revision":0}}),
    ] {
        let error = block_on(service::settings_post(&host, &db, payload)).unwrap_err();
        assert_eq!(error.status, 400);
    }
    host.enqueue(302, json!({"message":"moved"}));
    let error = block_on(service::settings_post(&host, &db, connect_payload(0, 0))).unwrap_err();
    assert_eq!(error.code, "github_redirect_rejected");
    assert!(!db.view().unwrap().connected);
    host.enqueue(200, json!({"login": "wrong"}));
    assert_eq!(
        block_on(service::settings_post(&host, &db, connect_payload(5, 0)))
            .unwrap_err()
            .status,
        409
    );
}

#[test]
fn api_request_enforces_paths_body_limits_and_generation_cas() {
    let host = FakeHost::new();
    let db = db();
    host.enqueue(200, json!({"login": "octocat"}));
    block_on(service::settings_post(&host, &db, connect_payload(0, 0))).unwrap();
    host.requests.lock().unwrap().clear();
    for path in [
        "https://evil.example/repos",
        "//evil.example/repos",
        "/repos/../admin",
        "/repos/%2e%2e/admin",
        "/repos/%2Fadmin",
        "/repos/a/b#frag",
        "/repos/a/b\nX: y",
    ] {
        let req = GithubAuthorityApiReq {
            accept: None,
            method: "GET".to_owned(),
            relative_path: path.to_owned(),
            body: None,
            expected_generation: Some(1),
            expected_policy_revision: Some(0),
        };
        let error = block_on(service::api_request(&host, &db, req)).unwrap_err();
        assert_eq!(error.status, 400, "{path}");
    }
    host.enqueue(200, json!({"ok": true}));
    let req = GithubAuthorityApiReq {
        accept: None,
        method: "GET".to_owned(),
        relative_path: "/repos/octocat/demo".to_owned(),
        body: None,
        expected_generation: Some(1),
        expected_policy_revision: Some(0),
    };
    let response = block_on(service::api_request(&host, &db, req)).unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.body.as_deref(), Some("{\"ok\":true}"));
    let sent = host.requests.lock().unwrap().pop().unwrap();
    assert_eq!(sent["url"], "https://api.github.com/repos/octocat/demo");
    let stale = GithubAuthorityApiReq {
        accept: None,
        method: "GET".to_owned(),
        relative_path: "/user".to_owned(),
        body: None,
        expected_generation: Some(0),
        expected_policy_revision: Some(0),
    };
    assert_eq!(
        block_on(service::api_request(&host, &db, stale))
            .unwrap_err()
            .status,
        409
    );
}
