#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, VecDeque};
use std::pin::pin;
use std::sync::Mutex;
use std::task::{Context, Poll, Waker};

use nacho_contracts::github::{
    GithubAuthMode, GithubAuthorityApiReq, GithubAuthorityDeleteRepoPolicyReq,
    GithubAuthoritySetCoauthorReq, GithubAuthoritySetGitIdentityReq,
    GithubAuthoritySetPolicyReq, GithubAuthoritySetRepoPolicyReq, GithubCloudRepoPolicy,
    GithubCloudWritePolicy,
};
use nacho_contracts::http::HttpResponse;
use crate::github_policy::effective_cloud_policy;
use nacho_contracts::services;
use serde_json::{Value, json};

use super::db::Db;
use super::host::{AuthorityHost, HostError, HostFuture};
use super::service;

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
        self.responses.lock().unwrap().push_back(HttpResponse {
            status,
            headers: BTreeMap::new(),
            body: body.to_string(),
        });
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
fn connect_validates_pinned_github_and_never_returns_token() {
    let host = FakeHost::new();
    let db = db();
    let initial = db.view().unwrap();
    assert!(!initial.connected);
    assert_eq!(initial.credential_generation, 0);
    assert_eq!(initial.policy, GithubCloudWritePolicy::FullAccess);
    host.enqueue(200, json!({"login": "octocat"}));
    let view = block_on(service::settings_post(&host, &db, connect_payload(0, 0))).unwrap();
    assert!(view.connected);
    assert_eq!(view.account.as_deref(), Some("octocat"));
    assert_eq!(view.credential_generation, 1);
    assert_eq!(view.capability_version, 1);
    let serialized = serde_json::to_string(&view).unwrap();
    assert!(!serialized.contains("ghp_test_secret"));
    let requests = host.requests.lock().unwrap().clone();
    assert_eq!(requests[0]["method"], "GET");
    assert_eq!(requests[0]["url"], "https://api.github.com/user");
    assert_eq!(
        requests[0]["headers"]["authorization"],
        "Bearer ghp_test_secret"
    );
    let raw = db.rows("SELECT token FROM github_cloud_account", vec![]).unwrap();
    assert_eq!(raw[0]["token"], "ghp_test_secret");
    assert_eq!(host.emitted.lock().unwrap().len(), 2);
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
fn generation_and_policy_revision_cas_disconnect_reset_tombstone() {
    let host = FakeHost::new();
    let db = db();
    host.enqueue(200, json!({"login": "octocat"}));
    let connected = block_on(service::settings_post(&host, &db, connect_payload(0, 0))).unwrap();
    assert_eq!(connected.credential_generation, 1);
    host.enqueue(200, json!({"login": "octocat"}));
    let conflict = block_on(service::settings_post(&host, &db, connect_payload(0, 0))).unwrap_err();
    assert_eq!(conflict.status, 409);
    let policy = block_on(service::settings_post(
        &host,
        &db,
        json!({"action":"set-policy","payload":{"policy":"ask","expected_generation":1,"expected_policy_revision":0}}),
    ))
    .unwrap();
    assert_eq!(policy.policy, GithubCloudWritePolicy::Ask);
    assert_eq!(policy.policy_revision, 1);
    let stale = block_on(service::settings_post(
        &host,
        &db,
        json!({"action":"set-policy","payload":{"policy":"read_only","expected_generation":1,"expected_policy_revision":0}}),
    ))
    .unwrap_err();
    assert_eq!(stale.status, 409);
    let disconnected = block_on(service::settings_post(
        &host,
        &db,
        json!({"action":"disconnect","payload":{"expected_generation":1,"expected_policy_revision":1}}),
    ))
    .unwrap();
    assert!(!disconnected.connected);
    assert_eq!(disconnected.credential_generation, 2);
    assert_eq!(disconnected.policy, GithubCloudWritePolicy::Ask);
    assert!(disconnected.warning.is_some());
    let token_null = db.rows("SELECT token, disconnected_at_ms FROM github_cloud_account", vec![]).unwrap();
    assert!(token_null[0]["token"].is_null());
    assert!(token_null[0]["disconnected_at_ms"].as_i64().is_some());
    let reset = block_on(service::settings_post(
        &host,
        &db,
        json!({"action":"reset","payload":{"expected_generation":2,"expected_policy_revision":1}}),
    ))
    .unwrap();
    assert_eq!(reset.credential_generation, 3);
    assert_eq!(reset.policy_revision, 2);
    assert_eq!(reset.policy, GithubCloudWritePolicy::FullAccess);
}

#[test]
fn installation_connect_requires_repo_listing_and_numeric_ids() {
    let host = FakeHost::new();
    let db = db();
    let payload = json!({
        "action":"connect",
        "payload":{
            "token":"ghs_install",
            "auth_mode":"app_installation",
            "app_id":"12",
            "installation_id":"34",
            "expected_generation":0,
            "expected_policy_revision":0
        }
    });
    host.enqueue(200, json!({"repositories":[{"owner":{"login":"acme"}}]}));
    let view = block_on(service::settings_post(&host, &db, payload)).unwrap();
    assert!(view.connected);
    assert_eq!(view.account.as_deref(), Some("acme"));
    assert_eq!(view.app_id.as_deref(), Some("12"));
    assert_eq!(view.installation_id.as_deref(), Some("34"));
    assert_eq!(view.auth_mode, Some(GithubAuthMode::AppInstallation));
    let request = host.requests.lock().unwrap()[0].clone();
    assert_eq!(
        request["url"],
        "https://api.github.com/installation/repositories?per_page=1"
    );
}

#[test]
fn repo_policy_overrides_are_cas_validated_and_exposed() {
    let db = db();
    let set = GithubAuthoritySetPolicyReq {
        policy: GithubCloudWritePolicy::FullAccess,
        expected_policy_revision: 0,
        expected_generation: Some(0),
        repo_policies: Some(vec![GithubCloudRepoPolicy {
            owner: "octocat".to_owned(),
            repo: "demo".to_owned(),
            access: Some(GithubCloudWritePolicy::ReadOnly),
            protected_branches: vec!["main".to_owned()],
            allowed_branch_prefixes: vec!["feature/".to_owned()],
            allow_tags: false,
            allow_delete: false,
        }]),
    };
    let view = service::set_policy_req(&db, set).unwrap();
    assert_eq!(view.policy_revision, 1);
    assert_eq!(view.repo_policies.len(), 1);
    let effective = effective_cloud_policy(
        view.policy,
        &view.repo_policies,
        "octocat",
        "demo",
    );
    assert_eq!(effective.access, GithubCloudWritePolicy::ReadOnly);
    assert_eq!(effective.protected_branches, vec!["main".to_owned()]);
    let added = service::set_repo_policy(
        &db,
        GithubAuthoritySetRepoPolicyReq {
            repo_policy: GithubCloudRepoPolicy {
                owner: "octocat".to_owned(),
                repo: "other".to_owned(),
                access: Some(GithubCloudWritePolicy::Ask),
                ..Default::default()
            },
            expected_policy_revision: 1,
            expected_generation: Some(0),
        },
    )
    .unwrap();
    assert_eq!(added.policy_revision, 2);
    assert_eq!(added.repo_policies.len(), 2);
    let removed = service::delete_repo_policy(
        &db,
        GithubAuthorityDeleteRepoPolicyReq {
            owner: "octocat".to_owned(),
            repo: "demo".to_owned(),
            expected_policy_revision: 2,
            expected_generation: Some(0),
        },
    )
    .unwrap();
    assert_eq!(removed.repo_policies.len(), 1);
}

#[test]
fn invalid_repository_is_rejected_before_saving() {
    let db = db();
    let invalid = service::set_repo_policy(
        &db,
        GithubAuthoritySetRepoPolicyReq {
            repo_policy: GithubCloudRepoPolicy {
                owner: "../bad".to_owned(),
                repo: "demo".to_owned(),
                ..Default::default()
            },
            expected_policy_revision: 0,
            expected_generation: Some(0),
        },
    );
    assert_eq!(invalid.unwrap_err().status, 400);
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

#[test]
fn api_request_allows_root_probe_for_gh_auth_status() {
    let host = FakeHost::new();
    let db = db();
    host.enqueue(200, json!({"login": "octocat"}));
    block_on(service::settings_post(&host, &db, connect_payload(0, 0))).unwrap();
    host.requests.lock().unwrap().clear();
    host.enqueue(200, json!({"current_user_url": "https://api.github.com/user"}));
    let req = GithubAuthorityApiReq {
        method: "GET".to_owned(),
        relative_path: "/".to_owned(),
        body: None,
        expected_generation: Some(1),
        expected_policy_revision: Some(0),
    };
    let response = block_on(service::api_request(&host, &db, req)).unwrap();
    assert_eq!(response.status, 200);
    let sent = host.requests.lock().unwrap().pop().unwrap();
    assert_eq!(sent["url"], "https://api.github.com/");
}

#[test]
fn api_request_rejects_large_bodies() {
    let host = FakeHost::new();
    let db = db();
    host.enqueue(200, json!({"login": "octocat"}));
    block_on(service::settings_post(&host, &db, connect_payload(0, 0))).unwrap();
    let large = GithubAuthorityApiReq {
        method: "POST".to_owned(),
        relative_path: "/repos/a/b/issues".to_owned(),
        body: Some(json!({"body": "x".repeat(1_100_000)})),
        expected_generation: Some(1),
        expected_policy_revision: Some(0),
    };
    assert_eq!(
        block_on(service::api_request(&host, &db, large))
            .unwrap_err()
            .status,
        413
    );
}

#[test]
fn upstream_auth_is_anonymous_only_when_disconnected_and_hides_token() {
    let host = FakeHost::new();
    let db = db();
    let anonymous = block_on(service::upstream_auth(&host, &db, None, None)).unwrap();
    assert!(anonymous.anonymous);
    assert!(anonymous.authorization.is_none());
    host.enqueue(200, json!({"login": "octocat"}));
    block_on(service::settings_post(&host, &db, connect_payload(0, 0))).unwrap();
    let connected = block_on(service::upstream_auth(&host, &db, Some(1), Some(0))).unwrap();
    assert!(!connected.anonymous);
    let header = connected.authorization.unwrap();
    assert!(header.starts_with("Basic "));
    assert!(!header.contains("ghp_test_secret"));
    assert_eq!(
        block_on(service::upstream_auth(&host, &db, Some(0), Some(0)))
            .err()
            .unwrap()
            .status,
        409
    );
}

#[test]
fn settings_errors_are_sanitized_and_unknown_actions_rejected() {
    let host = FakeHost::new();
    let db = db();
    for input in [
        json!({"action":"bogus"}),
        json!({"integration":"other","action":"status"}),
        json!({"action":"connect","payload":{"token":"x","expected_generation":0,"expected_policy_revision":0,"api_base":"https://evil"}}),
    ] {
        let error = block_on(service::settings_post(&host, &db, input)).unwrap_err();
        assert!(!error.message.contains("ghp_"));
        assert!(error.status >= 400);
    }
}

#[test]
fn repository_settings_keep_ask_default_and_require_fresh_revision_and_generation() {
    let host = FakeHost::new();
    let db = db();
    let post = |action: &str, payload: Value| {
        block_on(service::settings_post(
            &host,
            &db,
            json!({"integration":"github","action":action,"payload":payload}),
        ))
    };
    post(
        "set-policy",
        json!({"policy":"ask","expected_generation":0,"expected_policy_revision":0}),
    )
    .unwrap();
    let mut req = json!({
        "repo_policy":{"owner":"Octocat","repo":"demo","access":"full_access"},
        "expected_generation":0,"expected_policy_revision":1
    });
    let access = |repo: &str| {
        service::effective_policy(&db, "octocat", repo)
            .unwrap()
            .access
    };
    let view = post("set-repo-policy", req.clone()).unwrap();
    assert_eq!(view.policy, GithubCloudWritePolicy::Ask);
    assert_eq!(access("DEMO"), GithubCloudWritePolicy::FullAccess);
    assert_eq!(access("other"), GithubCloudWritePolicy::Ask);
    assert_eq!(
        post("set-repo-policy", req.clone()).unwrap_err().status,
        409
    );
    req["expected_policy_revision"] = json!(2);
    req["expected_generation"] = json!(1);
    assert_eq!(
        post("set-repo-policy", req.clone()).unwrap_err().status,
        409
    );
    req["expected_generation"] = json!(0);
    req["repo_policy"]["access"] = json!("read_only");
    let view = post("set-repo-policy", req).unwrap();
    assert_eq!(view.repo_policies.len(), 1);
    assert_eq!(access("demo"), GithubCloudWritePolicy::ReadOnly);
    let deleted = post(
        "delete-repo-policy",
        json!({
            "owner":"octocat","repo":"demo","expected_generation":0,"expected_policy_revision":3
        }),
    )
    .unwrap();
    assert!(deleted.repo_policies.is_empty());
    assert_eq!(deleted.policy, GithubCloudWritePolicy::Ask);
}

#[test]
fn desktop_api_requests_require_both_versions_and_do_not_change_settings() {
    let host = FakeHost::new();
    let db = db();
    host.enqueue(200, json!({"login": "octocat"}));
    let view = block_on(service::settings_post(&host, &db, connect_payload(0, 0))).unwrap();
    let mut input = json!({
        "integration":"github","action":"api-request","payload":{
            "method":"POST","relative_path":"/repos/octocat/demo/issues",
            "body":{"title":"test"},"expected_generation":view.credential_generation,
            "expected_policy_revision":view.policy_revision
        }
    });
    for key in ["expected_generation", "expected_policy_revision"] {
        let mut bad = input.clone();
        bad["payload"][key] = Value::Null;
        let err = block_on(service::settings_request(&host, &db, bad.clone())).unwrap_err();
        assert_eq!(err.status, 400);
        bad["payload"][key] = json!(999);
        let err = block_on(service::settings_request(&host, &db, bad)).unwrap_err();
        assert_eq!(err.status, 409);
    }
    host.enqueue(201, json!({"number":1}));
    let (response, changed) =
        block_on(service::settings_request(&host, &db, input.clone())).unwrap();
    assert!(!changed);
    assert_eq!(response["status"], 201);
    assert!(!response.to_string().contains("ghp_test_secret"));
    assert_eq!(host.emitted.lock().unwrap().len(), 2);
    input["payload"]["relative_path"] = json!("https://example.com/");
    assert!(block_on(service::settings_request(&host, &db, input)).is_err());
    let calls = host.requests.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(
        calls[1]["headers"]["authorization"],
        "Bearer ghp_test_secret"
    );
    assert_eq!(
        calls[1]["url"],
        "https://api.github.com/repos/octocat/demo/issues"
    );
}

fn device_action(action: &str, generation: u64, revision: u64) -> Value {
    json!({
        "action": action,
        "payload": {
            "expected_generation": generation,
            "expected_policy_revision": revision
        }
    })
}

#[test]
fn schema_migration_adds_expiring_token_columns() {
    let raw = rusqlite::Connection::open_in_memory().unwrap();
    raw.execute_batch("CREATE TABLE github_cloud_account (id INTEGER PRIMARY KEY CHECK (id = 1), connected INTEGER NOT NULL DEFAULT 0, token TEXT, auth_mode TEXT, identity TEXT, app_id TEXT, installation_id TEXT, credential_generation INTEGER NOT NULL DEFAULT 0, policy TEXT NOT NULL DEFAULT 'full_access', policy_revision INTEGER NOT NULL DEFAULT 0, repo_policies_json TEXT NOT NULL DEFAULT '[]', warning TEXT, created_at_ms INTEGER NOT NULL DEFAULT 0, updated_at_ms INTEGER NOT NULL DEFAULT 0, disconnected_at_ms INTEGER)").unwrap();
    let db = Db(Mutex::new(raw));
    db.initialize().unwrap();
    let columns = db
        .rows("PRAGMA table_info(github_cloud_account)", vec![])
        .unwrap();
    for name in [
        "refresh_token",
        "token_expires_at_ms",
        "refresh_token_expires_at_ms",
    ] {
        assert!(columns.iter().any(|row| row["name"] == name), "{name}");
    }
}

fn enqueue_device_start(host: &FakeHost) {
    host.enqueue(
        200,
        json!({
            "device_code":"device-secret",
            "user_code":"WDJB-MJHT",
            "verification_uri":"https://github.com/login/device",
            "expires_in":900,
            "interval":5
        }),
    );
}

fn enqueue_device_connect(host: &FakeHost, installs: u64) {
    host.enqueue(
        200,
        json!({
            "access_token":"ghu_secret",
            "refresh_token":"ghr_secret",
            "expires_in":28800,
            "refresh_token_expires_in":15897600
        }),
    );
    host.enqueue(200, json!({"login":"octocat"}));
    host.enqueue(
        200,
        json!({"total_count":installs,"installations":[]}),
    );
}

fn start_device(host: &FakeHost, db: &Db) -> nacho_contracts::github::GithubCloudAccountView {
    enqueue_device_start(host);
    block_on(service::settings_post(
        host,
        db,
        device_action("device-start", 0, 0),
    ))
    .unwrap()
}

fn connect_device(host: &FakeHost, db: &Db) -> nacho_contracts::github::GithubCloudAccountView {
    let started = start_device(host, db);
    assert!(started.device_flow.is_some());
    enqueue_device_connect(host, 0);
    block_on(service::settings_post(
        host,
        db,
        device_action("device-poll", 0, 0),
    ))
    .unwrap()
}

#[test]
fn device_start_and_cancel_show_code_without_exposing_device_secret() {
    let host = FakeHost::new();
    let db = db();
    let started = start_device(&host, &db);
    assert!(!started.connected);
    let flow = started.device_flow.clone().unwrap();
    assert_eq!(flow.user_code, "WDJB-MJHT");
    assert!(!serde_json::to_string(&started).unwrap().contains("device-secret"));
    {
        let calls = host.requests.lock().unwrap();
        assert_eq!(calls[0]["url"], "https://github.com/login/device/code");
        let body = calls[0]["body"].as_str().unwrap();
        assert!(body.contains("client_id=Iv23ct7kiaXnvL1SKkXh"));
        assert!(body.contains("offline_access"));
    }
    let cancelled = block_on(service::settings_post(
        &host,
        &db,
        device_action("device-cancel", 0, 0),
    ))
    .unwrap();
    assert!(cancelled.device_flow.is_none());
    assert!(db.load_device_flow().unwrap().is_none());
}

#[test]
fn device_poll_pending_keeps_the_verification_code() {
    let host = FakeHost::new();
    let db = db();
    start_device(&host, &db);
    host.enqueue(200, json!({"error":"authorization_pending"}));
    let pending = block_on(service::settings_post(
        &host,
        &db,
        device_action("device-poll", 0, 0),
    ))
    .unwrap();
    assert!(!pending.connected);
    assert_eq!(
        pending.device_flow.as_ref().map(|flow| flow.user_code.as_str()),
        Some("WDJB-MJHT")
    );
}

#[test]
fn device_poll_connects_identity_and_hides_tokens() {
    let host = FakeHost::new();
    let db = db();
    let connected = connect_device(&host, &db);
    assert!(connected.connected);
    assert_eq!(connected.auth_mode, Some(GithubAuthMode::AppUser));
    assert_eq!(connected.account.as_deref(), Some("octocat"));
    assert_eq!(connected.app_id.as_deref(), Some("6285716"));
    assert_eq!(connected.credential_generation, 1);
    assert!(connected.device_flow.is_none());
    assert!(connected.warning.as_deref().unwrap().contains("Install"));
    let serialized = serde_json::to_string(&connected).unwrap();
    assert!(!serialized.contains("ghu_secret"));
    assert!(!serialized.contains("ghr_secret"));
}

#[test]
fn device_poll_saves_expiring_tokens_and_requests() {
    let host = FakeHost::new();
    let db = db();
    connect_device(&host, &db);
    let raw = db
        .rows(
            "SELECT token,refresh_token,token_expires_at_ms,refresh_token_expires_at_ms FROM github_cloud_account",
            vec![],
        )
        .unwrap();
    assert_eq!(raw[0]["token"], "ghu_secret");
    assert_eq!(raw[0]["refresh_token"], "ghr_secret");
    assert!(raw[0]["token_expires_at_ms"].as_i64().is_some());
    assert!(raw[0]["refresh_token_expires_at_ms"].as_i64().is_some());
    let calls = host.requests.lock().unwrap();
    assert_eq!(calls.len(), 4);
    assert_eq!(calls[1]["url"], "https://github.com/login/oauth/access_token");
    assert_eq!(calls[2]["url"], "https://api.github.com/user");
    assert_eq!(
        calls[3]["url"],
        "https://api.github.com/user/installations?per_page=1"
    );
}

#[test]
fn check_installation_clears_missing_install_warning() {
    let host = FakeHost::new();
    let db = db();
    let connected = connect_device(&host, &db);
    assert!(connected.warning.is_some());
    host.enqueue(200, json!({"total_count":1,"installations":[{"id":1}]}));
    let checked = block_on(service::settings_post(
        &host,
        &db,
        device_action("check-installation", 1, 0),
    ))
    .unwrap();
    assert!(checked.warning.is_none());
}

#[test]
fn device_poll_denial_clears_pending_code() {
    let host = FakeHost::new();
    let db = db();
    start_device(&host, &db);
    host.enqueue(200, json!({"error":"access_denied"}));
    let denied = block_on(service::settings_post(
        &host,
        &db,
        device_action("device-poll", 0, 0),
    ))
    .unwrap_err();
    assert_eq!(denied.code, "github_auth_denied");
    assert!(db.load_device_flow().unwrap().is_none());
    let missing = block_on(service::settings_post(
        &host,
        &db,
        device_action("device-poll", 0, 0),
    ))
    .unwrap_err();
    assert_eq!(missing.code, "invalid_request");
}

#[test]
fn expiring_github_app_token_refreshes_without_bumping_generation() {
    let host = FakeHost::new();
    let db = db();
    host.enqueue(200, json!({"login":"octocat"}));
    let connected = block_on(service::settings_post(&host, &db, connect_payload(0, 0))).unwrap();
    {
        let conn = db.0.lock().unwrap();
        conn.execute(
            "UPDATE github_cloud_account SET auth_mode='app_user',token='ghu_old',refresh_token='ghr_old',token_expires_at_ms=1,refresh_token_expires_at_ms=9999999999999 WHERE id=1",
            [],
        )
        .unwrap();
    }
    let req = |path: &str| GithubAuthorityApiReq {
        method: "GET".to_owned(),
        relative_path: path.to_owned(),
        body: None,
        expected_generation: Some(connected.credential_generation),
        expected_policy_revision: Some(connected.policy_revision),
    };
    host.enqueue(
        200,
        json!({
            "access_token":"ghu_new",
            "refresh_token":"ghr_new",
            "expires_in":28800,
            "refresh_token_expires_in":15897600
        }),
    );
    host.enqueue(200, json!({"id":1}));
    let response = block_on(service::api_request(&host, &db, req("/repos/octocat/demo"))).unwrap();
    assert_eq!(response.status, 200);
    let calls = host.requests.lock().unwrap().clone();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[1]["url"], "https://github.com/login/oauth/access_token");
    let refresh_body = calls[1]["body"].as_str().unwrap();
    assert!(refresh_body.contains("grant_type=refresh_token"));
    assert!(refresh_body.contains("refresh_token=ghr_old"));
    assert_eq!(calls[2]["headers"]["authorization"], "Bearer ghu_new");
    let raw = db
        .rows(
            "SELECT token,refresh_token,credential_generation,policy_revision FROM github_cloud_account",
            vec![],
        )
        .unwrap();
    assert_eq!(raw[0]["token"], "ghu_new");
    assert_eq!(raw[0]["refresh_token"], "ghr_new");
    assert_eq!(raw[0]["credential_generation"], 1);
    assert_eq!(raw[0]["policy_revision"], 0);
    host.enqueue(200, json!({"id":2}));
    let second =
        block_on(service::api_request(&host, &db, req("/repos/octocat/demo"))).unwrap();
    assert_eq!(second.status, 200);
    assert_eq!(host.requests.lock().unwrap().len(), 4);
}

#[test]
#[allow(clippy::too_many_lines, clippy::cognitive_complexity)]
fn git_identity_uses_profile_defaults_overrides_and_clears_on_replacement() {
    let host = FakeHost::new();
    let db = db();
    let initial = service::runtime_auth(&db).unwrap();
    assert!(!initial.connected);
    assert_eq!(initial.git_name, "Nacho");
    assert_eq!(initial.git_email, "nacho@local");
    host.enqueue(
        200,
        json!({
            "login":"octocat",
            "id":583231,
            "name":"The Octocat",
            "email":"octocat@github.com"
        }),
    );
    let view = block_on(service::settings_post(&host, &db, connect_payload(0, 0))).unwrap();
    assert_eq!(view.git_identity.name, "The Octocat");
    assert_eq!(view.git_identity.email, "octocat@github.com");
    assert_eq!(view.git_identity_revision, 1);
    let runtime = service::runtime_auth(&db).unwrap();
    assert_eq!(runtime.git_name, "The Octocat");
    assert_eq!(runtime.git_email, "octocat@github.com");
    let request = |name: Option<&str>, email: Option<&str>, revision: u64| {
        GithubAuthoritySetGitIdentityReq {
            git_name: name.map(str::to_owned),
            git_email: email.map(str::to_owned),
            expected_generation: Some(1),
            expected_policy_revision: 0,
            expected_git_identity_revision: revision,
        }
    };
    assert_eq!(
        service::set_git_identity(&db, request(Some("Custom"), Some("invalid"), 1))
            .unwrap_err()
            .status,
        400
    );
    assert_eq!(
        service::set_git_identity(&db, request(Some("Custom"), None, 0))
            .unwrap_err()
            .status,
        409
    );
    let overridden = service::set_git_identity(
        &db,
        request(Some("Custom Name"), Some("custom@example.com"), 1),
    )
    .unwrap();
    assert_eq!(overridden.git_identity.name, "Custom Name");
    assert_eq!(overridden.git_identity.email, "custom@example.com");
    assert_eq!(
        overridden.git_name_override.as_deref(),
        Some("Custom Name")
    );
    assert_eq!(
        overridden.git_email_override.as_deref(),
        Some("custom@example.com")
    );
    assert_eq!(overridden.git_identity_revision, 2);
    assert_eq!(overridden.policy_revision, 0);
    host.enqueue(
        200,
        json!({"login":"octocat","id":583231,"name":"Renamed","email":null}),
    );
    let reconnect = block_on(service::settings_post(&host, &db, connect_payload(1, 0))).unwrap();
    assert_eq!(reconnect.credential_generation, 2);
    assert_eq!(reconnect.git_identity.name, "Custom Name");
    assert_eq!(reconnect.git_identity.email, "custom@example.com");
    assert!(reconnect.git_identity_revision > overridden.git_identity_revision);
    host.enqueue(200, json!({"login":"hubot","id":2,"name":null,"email":null}));
    let replaced = block_on(service::settings_post(&host, &db, connect_payload(2, 0))).unwrap();
    assert_eq!(replaced.credential_generation, 3);
    assert!(replaced.git_name_override.is_none());
    assert!(replaced.git_email_override.is_none());
    assert_eq!(replaced.git_identity.name, "hubot");
    assert_eq!(
        replaced.git_identity.email,
        "2+hubot@users.noreply.github.com"
    );
    let current = replaced.clone();
    let overridden = service::set_git_identity(
        &db,
        GithubAuthoritySetGitIdentityReq {
            git_name: Some("Temporary".to_owned()),
            git_email: Some("temporary@example.com".to_owned()),
            expected_generation: Some(3),
            expected_policy_revision: 0,
            expected_git_identity_revision: current.git_identity_revision,
        },
    )
    .unwrap();
    assert_eq!(overridden.git_identity.name, "Temporary");
    let reset = block_on(service::settings_post(
        &host,
        &db,
        json!({"action":"reset","payload":{"expected_generation":3,"expected_policy_revision":0}}),
    ))
    .unwrap();
    assert!(!reset.connected);
    assert!(reset.git_name_override.is_none());
    assert!(reset.git_email_override.is_none());
    assert_eq!(reset.git_identity.name, "Nacho");
    assert_eq!(reset.git_identity.email, "nacho@local");
}

#[test]
fn coauthor_commits_defaults_on_persists_and_resets() {
    let host = FakeHost::new();
    let db = db();
    let initial = service::runtime_auth(&db).unwrap();
    assert!(initial.coauthor_commits);
    host.enqueue(200, json!({"login":"octocat","id":583231,"name":"Octo Cat","email":null}));
    let connected = block_on(service::settings_post(&host, &db, connect_payload(0, 0))).unwrap();
    assert!(connected.coauthor_commits);
    assert_eq!(connected.git_identity_revision, 1);
    let disabled = service::set_coauthor(
        &db,
        GithubAuthoritySetCoauthorReq {
            coauthor_commits: false,
            expected_generation: Some(1),
            expected_policy_revision: 0,
            expected_git_identity_revision: 1,
        },
    )
    .unwrap();
    assert!(!disabled.coauthor_commits);
    assert_eq!(disabled.git_identity_revision, 2);
    assert!(!service::runtime_auth(&db).unwrap().coauthor_commits);
    let stale = service::set_coauthor(
        &db,
        GithubAuthoritySetCoauthorReq {
            coauthor_commits: true,
            expected_generation: Some(1),
            expected_policy_revision: 0,
            expected_git_identity_revision: 1,
        },
    )
    .unwrap_err();
    assert_eq!(stale.status, 409);
    host.enqueue(200, json!({"login":"octocat","id":583231,"name":"Octo Cat","email":null}));
    let reconnect = block_on(service::settings_post(&host, &db, connect_payload(1, 0))).unwrap();
    assert!(!reconnect.coauthor_commits);
    let reset = block_on(service::settings_post(
        &host,
        &db,
        json!({"action":"reset","payload":{"expected_generation":2,"expected_policy_revision":0}}),
    ))
    .unwrap();
    assert!(reset.coauthor_commits);
}
