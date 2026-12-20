#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;

use nacho_contracts::github::{
    GithubAuthMode, GithubAuthorityApiReq, GithubAuthoritySetPolicyReq, GithubCloudAccountView,
    GithubCloudRepoPolicy, GithubCloudWritePolicy, GithubConfigureReq,
};
use nacho_contracts::services;
use nacho_contracts::storage::{
    KvComparePutReq, KvDeleteReq, KvGetReq, KvGetRes, KvListReq, KvListRes, KvPutReq,
};
use base64::Engine as _;
use nacho_contracts::github::CloudPushIntentReq;
use nacho_contracts::tools::InvokeToolReq;
use sha1::{Digest, Sha1};
use nacho_contracts::ui::UiActionReq;
use nacho_contracts::workspace_git::WorkspaceGitProofCommit;
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture};

struct CloudHost {
    kv: Mutex<BTreeMap<(String, String), Value>>,
    view: Mutex<GithubCloudAccountView>,
    authority_fail: Mutex<bool>,
    authority_calls: Mutex<Vec<(String, Value)>>,
    api_requests: Mutex<Vec<GithubAuthorityApiReq>>,
    api_responses: Mutex<VecDeque<(u16, Value)>>,
    workspace_git_calls: Mutex<Vec<(String, Value)>>,
    workspace_git_info: Mutex<Value>,
    workspace_git_proof: Mutex<Value>,
    workspace_git_push: Mutex<Value>,
    workspace_git_arm: Mutex<Value>,
}

impl CloudHost {
    fn new() -> Self {
        Self {
            kv: Mutex::new(BTreeMap::new()),
            view: Mutex::new(GithubCloudAccountView {
                connected: true,
                auth_mode: Some(GithubAuthMode::Token),
                account: Some("octocat".to_owned()),
                credential_generation: 3,
                policy: GithubCloudWritePolicy::FullAccess,
                policy_revision: 7,
                capability_version: 1,
                repo_policies: Vec::new(),
                ..Default::default()
            }),
            authority_fail: Mutex::new(false),
            authority_calls: Mutex::new(Vec::new()),
            api_requests: Mutex::new(Vec::new()),
            api_responses: Mutex::new(VecDeque::new()),
            workspace_git_calls: Mutex::new(Vec::new()),
            workspace_git_info: Mutex::new(Value::Null),
            workspace_git_proof: Mutex::new(Value::Null),
            workspace_git_push: Mutex::new(json!({
                "ok": true,
                "summary": "pushed",
                "confirmed_sha": "2222222222222222222222222222222222222222"
            })),
            workspace_git_arm: Mutex::new(json!({"permit_id":"permit-1","state":"issued"})),
        }
    }

    fn configure_view(&self, update: impl FnOnce(&mut GithubCloudAccountView)) {
        let mut view = self.view.lock().unwrap();
        update(&mut view);
    }

    fn enqueue_api(&self, status: u16, body: Value) {
        self.api_responses.lock().unwrap().push_back((status, body));
    }

    fn set_workspace_git(&self, method: &str, value: Value) {
        match method {
            "info" => *self.workspace_git_info.lock().unwrap() = value,
            "prove" => *self.workspace_git_proof.lock().unwrap() = value,
            "push_exact" => *self.workspace_git_push.lock().unwrap() = value,
            "arm_write" => *self.workspace_git_arm.lock().unwrap() = value,
            _ => {}
        }
    }

    fn workspace_git(&self, method: &str, input: Value) -> Result<Value, HostError> {
        self.workspace_git_calls
            .lock()
            .unwrap()
            .push((method.to_owned(), input));
        let value = match method {
            "info" => self.workspace_git_info.lock().unwrap().clone(),
            "prove" => self.workspace_git_proof.lock().unwrap().clone(),
            "push_exact" => self.workspace_git_push.lock().unwrap().clone(),
            "arm_write" => self.workspace_git_arm.lock().unwrap().clone(),
            other => return Err(HostError::new("unknown_method", other)),
        };
        Ok(value)
    }

    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match service {
            services::GITHUB_AUTHORITY => self.authority(method, input),
            services::WORKSPACE_GIT => self.workspace_git(method, input),
            services::STORAGE => self.storage(method, input),
            services::TOOLS | "service.ui.shell" | services::ACCOUNTS | services::DECISIONS => {
                Ok(Value::Null)
            }
            services::SESSION if method == "get_session" => Ok(json!({"session": null})),
            services::RUNTIMES if method == "list" => Ok(json!({"runtimes": [], "default_runtime_id": "local"})),
            _ => Err(HostError::new("service_not_found", format!("{service}.{method}"))),
        }
    }

    fn authority(&self, method: &str, input: Value) -> Result<Value, HostError> {
        if *self.authority_fail.lock().unwrap() {
            return Err(HostError::new(
                "github_authority_unavailable",
                "offline",
            ));
        }
        self.authority_calls
            .lock()
            .unwrap()
            .push((method.to_owned(), input.clone()));
        match method {
            "account_status" => serde_json::to_value(self.view.lock().unwrap().clone())
                .map_err(|_| HostError::new("encode", "encode")),
            "set_policy" => {
                let req: GithubAuthoritySetPolicyReq = serde_json::from_value(input)
                    .map_err(|_| HostError::new("invalid", "invalid"))?;
                let mut view = self.view.lock().unwrap();
                if req.expected_policy_revision != view.policy_revision {
                    return Err(HostError::new("conflict", "stale policy revision"));
                }
                view.policy = req.policy;
                view.policy_revision += 1;
                if let Some(policies) = req.repo_policies {
                    view.repo_policies = policies;
                }
                serde_json::to_value(view.clone())
                    .map_err(|_| HostError::new("encode", "encode"))
            }
            "api_request" => {
                let req: GithubAuthorityApiReq = serde_json::from_value(input)
                    .map_err(|_| HostError::new("invalid", "invalid"))?;
                self.api_requests.lock().unwrap().push(req);
                let (status, body) = self
                    .api_responses
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or((200, json!({})));
                Ok(json!({
                    "status": status,
                    "headers": {},
                    "body": body.to_string()
                }))
            }
            "get_credential" => Err(HostError::new("forbidden_caller", "denied")),
            other => Err(HostError::new("unknown_method", other)),
        }
    }

    fn storage(&self, method: &str, input: Value) -> Result<Value, HostError> {
        match method {
            "kv_get" => {
                let req: KvGetReq = serde_json::from_value(input).unwrap();
                let value = self
                    .kv
                    .lock()
                    .unwrap()
                    .get(&(req.namespace, req.key))
                    .cloned();
                Ok(serde_json::to_value(KvGetRes { value }).unwrap())
            }
            "kv_put" => {
                let req: KvPutReq = serde_json::from_value(input).unwrap();
                self.kv
                    .lock()
                    .unwrap()
                    .insert((req.namespace, req.key), req.value);
                Ok(Value::Null)
            }
            "kv_delete" => {
                let req: KvDeleteReq = serde_json::from_value(input).unwrap();
                self.kv.lock().unwrap().remove(&(req.namespace, req.key));
                Ok(Value::Null)
            }
            "kv_list" => {
                let req: KvListReq = serde_json::from_value(input).unwrap();
                let entries = self
                    .kv
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|((ns, key), _)| ns == &req.namespace && key.starts_with(&req.prefix))
                    .map(|((_, key), value)| nacho_contracts::storage::KvEntry {
                        key: key.clone(),
                        value: value.clone(),
                    })
                    .collect();
                Ok(serde_json::to_value(KvListRes { entries }).unwrap())
            }
            "kv_compare_put" => {
                let req: KvComparePutReq = serde_json::from_value(input).unwrap();
                let mut guard = self.kv.lock().unwrap();
                let current = guard
                    .get(&(req.write.namespace.clone(), req.write.key.clone()))
                    .cloned();
                if current != req.expected {
                    return Ok(Value::Bool(false));
                }
                guard.insert((req.write.namespace, req.write.key), req.write.value);
                Ok(Value::Bool(true))
            }
            other => Err(HostError::new("unknown_method", other)),
        }
    }
}

impl Host for CloudHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        let result = self.handle(service, method, input);
        Box::pin(std::future::ready(result))
    }

    fn emit<'a>(&'a self, _topic: &'a str, _data: Value) -> HostFuture<'a, Result<(), HostError>> {
        Box::pin(std::future::ready(Ok(())))
    }

    fn cloud(&self) -> bool {
        true
    }
}

fn block_on<F: std::future::Future>(future: F) -> F::Output {
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};
    let mut future = pin!(future);
    let mut cx = Context::from_waker(Waker::noop());
    match future.as_mut().poll(&mut cx) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("unexpected pending"),
    }
}

fn dispatch(host: &CloudHost, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
    block_on(api::dispatch(host, service, method, input))
}

fn legacy_op() -> Value {
    serde_json::to_value(crate::write::WriteOp::CreateIssue(
        crate::ops::CreateIssueArgs {
            owner: "o".into(),
            repo: "r".into(),
            title: "t".into(),
            body: None,
            labels: Vec::new(),
        },
    ))
    .unwrap()
}

fn legacy_request(op: &Value, id: &str, state: &str) -> Value {
    json!({
        "id": id,
        "state": state,
        "session_id": "s",
        "root_session_id": "s",
        "tool_name": "github_create_issue",
        "invocation": {},
        "account": "old",
        "api_base": "https://api.github.com",
        "config_marker": "old",
        "op": op,
        "summary": "s",
        "detail": "d",
        "created_at_ms": 1,
        "expires_at_ms": 100
    })
}

fn seed_legacy(host: &CloudHost) {
    let op = legacy_op();
    let mut kv = host.kv.lock().unwrap();
    kv.insert(("github".into(), "config".into()), json!({"token": "old"}));
    kv.insert(("github".into(), "write_policy".into()), json!("full_access"));
    kv.insert(("github".into(), "write_grant".into()), json!({}));
    kv.insert(
        ("github".into(), "write_request:pending".into()),
        legacy_request(&op, "pending", "pending"),
    );
    kv.insert(
        ("github".into(), "write_request:dispatching".into()),
        legacy_request(&op, "dispatching", "dispatching"),
    );
    kv.insert(
        ("github".into(), "write_request:done".into()),
        legacy_request(&op, "done", "succeeded"),
    );
}

#[test]
fn cloud_mount_migrates_legacy_state_and_marks_inflight_failed() {
    let host = CloudHost::new();
    seed_legacy(&host);
    block_on(crate::api::mount(&host)).unwrap();
    let kv = host.kv.lock().unwrap();
    for key in ["config", "write_policy", "write_grant"] {
        assert!(!kv.contains_key(&("github".to_owned(), key.to_owned())), "{key}");
    }
    let pending: Value = kv.get(&("github".into(), "write_request:pending".into())).unwrap().clone();
    assert_eq!(pending["state"], "failed");
    assert!(pending["result_summary"].as_str().unwrap().contains("reconnect"));
    let dispatching: Value = kv
        .get(&("github".into(), "write_request:dispatching".into()))
        .unwrap()
        .clone();
    assert_eq!(dispatching["state"], "failed");
    let done: Value = kv.get(&("github".into(), "write_request:done".into())).unwrap().clone();
    assert_eq!(done["state"], "succeeded");
}

#[test]
fn cloud_mount_preserves_cloud_pending_requests() {
    let host = CloudHost::new();
    let op = legacy_op();
    let mut request = legacy_request(&op, "cloud-pending", "pending");
    request["config_marker"] = json!("cloud:3:7");
    host.kv.lock().unwrap().insert(
        ("github".into(), "write_request:cloud-pending".into()),
        request,
    );
    block_on(crate::api::mount(&host)).unwrap();
    let kv = host.kv.lock().unwrap();
    let pending: Value = kv
        .get(&("github".into(), "write_request:cloud-pending".into()))
        .unwrap()
        .clone();
    assert_eq!(pending["state"], "pending");
}

#[test]
fn cloud_credential_and_local_routes_are_denied() {
    let host = CloudHost::new();
    let denied = dispatch(
        &host,
        services::GITHUB,
        "get_credential",
        json!({"host":"api.github.com","scopes":["repo"]}),
    )
    .unwrap_err();
    assert_eq!(denied.code, "forbidden_caller");
    let configure = dispatch(
        &host,
        services::GITHUB,
        "configure",
        json!(GithubConfigureReq {
            token: "x".into(),
            auth_mode: GithubAuthMode::Token,
            app_id: None,
            installation_id: None,
            api_base: None,
        }),
    )
    .unwrap_err();
    assert_eq!(configure.code, "cloud_settings_required");
    let sign_in = dispatch(&host, services::GITHUB, "sign_in", Value::Null).unwrap_err();
    assert_eq!(sign_in.code, "cloud_settings_required");
    let ui = dispatch(
        &host,
        services::GITHUB,
        "ui_action",
        json!(UiActionReq {
            surface_id: "s".into(),
            plugin_id: "nacho.github".into(),
            service: services::GITHUB.into(),
            action_id: "configure_token".into(),
            payload: json!({"token":"x"}),
        }),
    )
    .unwrap();
    assert_eq!(ui["ok"], false);
}

#[test]
fn cloud_authority_failure_fails_closed_and_disconnected_is_unconfigured() {
    let host = CloudHost::new();
    *host.authority_fail.lock().unwrap() = true;
    let failed = dispatch(&host, services::GITHUB, "status", Value::Null).unwrap_err();
    assert_eq!(failed.code, "github_authority_unavailable");
    let write = dispatch(
        &host,
        services::GITHUB,
        "invoke_tool",
        json!(InvokeToolReq {
            session_id: "s1".into(),
            tool_name: "github_create_issue".into(),
            arguments: json!({"owner":"octocat","repo":"demo","title":"x"}),
            invocation: None,
        }),
    )
    .unwrap_err();
    assert_eq!(write.code, "github_authority_unavailable");
    *host.authority_fail.lock().unwrap() = false;
    host.configure_view(|view| view.connected = false);
    let unconfigured = dispatch(
        &host,
        services::GITHUB,
        "invoke_tool",
        json!(InvokeToolReq {
            session_id: "s1".into(),
            tool_name: "github_create_issue".into(),
            arguments: json!({"owner":"octocat","repo":"demo","title":"x"}),
            invocation: None,
        }),
    )
    .unwrap_err();
    assert_eq!(unconfigured.code, "github_unconfigured");
}

#[test]
fn cloud_repo_override_blocks_writes_and_isolated_policy_cas_forwards() {
    let host = CloudHost::new();
    host.configure_view(|view| {
        view.repo_policies = vec![GithubCloudRepoPolicy {
            owner: "octocat".into(),
            repo: "demo".into(),
            access: Some(GithubCloudWritePolicy::ReadOnly),
            protected_branches: vec!["main".into()],
            allowed_branch_prefixes: vec!["feature/".into()],
            ..Default::default()
        }];
    });
    let read_only = dispatch(
        &host,
        services::GITHUB,
        "invoke_tool",
        json!(InvokeToolReq {
            session_id: "s1".into(),
            tool_name: "github_create_issue".into(),
            arguments: json!({"owner":"octocat","repo":"demo","title":"x"}),
            invocation: None,
        }),
    )
    .unwrap_err();
    assert_eq!(read_only.code, "github_read_only");
    let branch = block_on(crate::write::policy::validate_branch_policy(
        &host, "octocat", "demo", "main",
    ))
    .unwrap_err();
    assert_eq!(branch.code, "protected_branch");
    let prefix = block_on(crate::write::policy::validate_branch_policy(
        &host, "octocat", "demo", "other",
    ))
    .unwrap_err();
    assert_eq!(prefix.code, "branch_prefix_not_allowed");
    block_on(crate::write::policy::validate_branch_policy(
        &host,
        "octocat",
        "demo",
        "feature/x",
    ))
    .unwrap();
    let action = dispatch(
        &host,
        services::GITHUB,
        "ui_action",
        json!(UiActionReq {
            surface_id: "s".into(),
            plugin_id: "nacho.github".into(),
            service: services::GITHUB.into(),
            action_id: "set_write_policy".into(),
            payload: json!({"policy":"ask"}),
        }),
    )
    .unwrap();
    assert_eq!(action["ok"], true);
    assert_eq!(host.view.lock().unwrap().policy_revision, 8);
    let calls = host.authority_calls.lock().unwrap();
    assert!(calls.iter().any(|(method, _)| method == "set_policy"));
}

#[test]
fn cloud_ask_decision_links_generation_and_policy_revision_to_api_requests() {
    let host = CloudHost::new();
    host.configure_view(|view| view.policy = GithubCloudWritePolicy::Ask);
    host.enqueue_api(
        200,
        json!({"permissions": {"push": true, "triage": true}}),
    );
    host.enqueue_api(
        200,
        json!({"number":5,"title":"Issue","state":"open","html_url":"https://github.com/octocat/demo/issues/5"}),
    );
    let pending = dispatch(
        &host,
        services::GITHUB,
        "invoke_tool",
        json!(InvokeToolReq {
            session_id: "s1".into(),
            tool_name: "github_create_issue".into(),
            arguments: json!({"owner":"octocat","repo":"demo","title":"Issue","labels":["bug"]}),
            invocation: Some(nacho_contracts::tools::ToolInvocation {
                turn_id: None,
                call_id: Some("call-1".into()),
                external: false,
            }),
        }),
    )
    .unwrap();
    assert!(pending["pending"]["request_id"].as_str().is_some());
    let request_id = pending["pending"]["request_id"].as_str().unwrap().to_owned();
    let stored: Value = host
        .kv
        .lock()
        .unwrap()
        .get(&("github".into(), format!("write_request:{request_id}")))
        .unwrap()
        .clone();
    assert_eq!(stored["config_marker"], "cloud:3:7");
    host.enqueue_api(
        201,
        json!({"number":6,"title":"Issue","state":"open","html_url":"https://github.com/octocat/demo/issues/6"}),
    );
    let resolved = dispatch(
        &host,
        services::GITHUB,
        "resolve_decision",
        json!({"request_id": request_id, "action_id": "accept"}),
    )
    .unwrap();
    assert_eq!(resolved["ok"], true);
    let requests = host.api_requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].method, "POST");
    assert_eq!(requests[1].expected_generation, Some(3));
    assert_eq!(requests[1].expected_policy_revision, Some(7));
}

const NEW_SHA: &str = "2222222222222222222222222222222222222222";
const OLD_SHA: &str = "1111111111111111111111111111111111111111";
const ZERO_SHA: &str = "0000000000000000000000000000000000000000";

fn commit_proof() -> (String, Value) {
    let tree = "a".repeat(40);
    let raw = format!(
        "tree {tree}\nauthor Test <test@example.test> 1 +0000\ncommitter Test <test@example.test> 1 +0000\n\nnew\n"
    );
    let mut hasher = Sha1::new();
    hasher.update(format!("commit {}\0", raw.len()).as_bytes());
    hasher.update(raw.as_bytes());
    let oid: String = hasher.finalize().iter().map(|byte| format!("{byte:02x}")).collect();
    let proof = json!({
        "new_oid": oid,
        "old_oid": ZERO_SHA,
        "commits": [{
            "oid": oid,
            "raw_commit_base64": base64::engine::general_purpose::STANDARD.encode(raw.as_bytes())
        }],
        "shallow": false
    });
    (oid, proof)
}

fn repo_response() -> Value {
    json!({"id": 42, "full_name": "octocat/demo", "permissions": {"push": true}})
}

fn ref_response(sha: &str) -> Value {
    json!({"object": {"sha": sha}})
}

fn configure_push_fixture(host: &CloudHost, ask: bool) -> String {
    host.configure_view(|view| {
        view.policy = if ask {
            GithubCloudWritePolicy::Ask
        } else {
            GithubCloudWritePolicy::FullAccess
        };
    });
    let (new_sha, proof) = commit_proof();
    host.set_workspace_git(
        "info",
        json!({
            "branch": "main",
            "head_sha": new_sha,
            "ref_name": "refs/heads/main",
            "remote_url": "https://worker.test/git/v1/s/octocat/demo.git",
            "dirty": false,
            "owner": "octocat",
            "repo": "demo",
            "repo_id": 42,
            "binding_generation": 1,
            "credential_generation": 3,
            "policy_revision": 7,
            "target": {
                "provider_id": "cloudflare",
                "provider_service": "service.sandbox.cloudflare",
                "instance_id": "instance-1",
                "instance_generation": 1,
                "boot_id": "boot-1"
            },
            "workspace_session_id": "root"
        }),
    );
    host.set_workspace_git("prove", proof);
    host.set_workspace_git(
        "push_exact",
        json!({"ok": true, "summary": "pushed", "confirmed_sha": new_sha}),
    );
    new_sha
}

fn cloud_invoke(host: &CloudHost, tool: &str, arguments: Value) -> Result<Value, HostError> {
    dispatch(
        host,
        services::GITHUB,
        "invoke_tool",
        json!(InvokeToolReq {
            session_id: "logical".into(),
            tool_name: tool.into(),
            arguments,
            invocation: Some(nacho_contracts::tools::ToolInvocation {
                turn_id: Some(1),
                call_id: Some("call-push".into()),
                external: false,
            }),
        }),
    )
}

fn enqueue_managed_full(host: &CloudHost, new_sha: &str) {
    host.enqueue_api(200, repo_response());
    host.enqueue_api(404, json!({"message": "Not Found"}));
    host.enqueue_api(200, repo_response());
    host.enqueue_api(404, json!({"message": "Not Found"}));
    host.enqueue_api(200, ref_response(new_sha));
}

#[test]
#[allow(clippy::too_many_lines)]
fn managed_cloud_push_full_executes_pinned_and_confirms_once() {
    let host = CloudHost::new();
    let new_sha = configure_push_fixture(&host, false);
    enqueue_managed_full(&host, &new_sha);
    let result = cloud_invoke(&host, "github_push", json!({})).unwrap();
    let tool: nacho_contracts::tools::InvokeToolRes = serde_json::from_value(result).unwrap();
    assert!(tool.ok, "{tool:?}");
    assert!(tool.pending.is_none());
    let calls = host.workspace_git_calls.lock().unwrap();
    let push = calls
        .iter()
        .find(|(method, _)| method == "push_exact")
        .map(|(_, input)| input.clone())
        .unwrap();
    assert_eq!(push["source_sha"], new_sha);
    assert_eq!(push["expected_remote_sha"], Value::Null);
    assert_eq!(push["target"]["instance_id"], "instance-1");
    assert_eq!(push["binding_generation"], 1);
    assert_eq!(push["authorization"], "current_full_access");
    let request_id = push["write_request_id"].as_str().unwrap().to_owned();
    let stored: Value = host
        .kv
        .lock()
        .unwrap()
        .get(&("github".into(), format!("write_request:{request_id}")))
        .unwrap()
        .clone();
    assert_eq!(stored["state"], "succeeded");
    assert!(stored["finish_marker"].is_string());
    assert_eq!(
        host.api_requests
            .lock()
            .unwrap()
            .iter()
            .filter(|item| item.method == "GET" && item.relative_path.contains("/git/ref/"))
            .count(),
        3
    );
}

#[test]
fn managed_cloud_push_failure_does_not_retry_or_failover() {
    let host = CloudHost::new();
    configure_push_fixture(&host, false);
    host.set_workspace_git(
        "push_exact",
        json!({"ok": false, "summary": "sandbox changed", "detail": "Pinned VM was replaced."}),
    );
    host.enqueue_api(200, repo_response());
    host.enqueue_api(404, json!({"message": "Not Found"}));
    host.enqueue_api(200, repo_response());
    host.enqueue_api(404, json!({"message": "Not Found"}));
    let result = cloud_invoke(&host, "github_push", json!({})).unwrap();
    let tool: nacho_contracts::tools::InvokeToolRes = serde_json::from_value(result).unwrap();
    assert!(!tool.ok);
    assert!(tool.summary.contains("Pinned VM was replaced"), "{tool:?}");
    let calls = host.workspace_git_calls.lock().unwrap();
    assert_eq!(
        calls.iter().filter(|(method, _)| method == "push_exact").count(),
        1
    );
    assert_eq!(
        host.api_requests
            .lock()
            .unwrap()
            .iter()
            .filter(|item| item.path_ends("/git/ref/heads/main"))
            .count(),
        2
    );
}

trait ApiPathExt {
    fn path_ends(&self, suffix: &str) -> bool;
}

impl ApiPathExt for GithubAuthorityApiReq {
    fn path_ends(&self, suffix: &str) -> bool {
        self.relative_path.ends_with(suffix)
    }
}

fn push_intent(new_sha: &str) -> CloudPushIntentReq {
    CloudPushIntentReq {
        invocation_id: "giti_1".into(),
        kind: "user".into(),
        logical_session_id: "logical".into(),
        root_session_id: "root".into(),
        workspace_session_id: "root".into(),
        turn_id: Some(1),
        call_id: Some("call-push".into()),
        external: false,
        binding_generation: 1,
        owner: "octocat".into(),
        repo: "demo".into(),
        repo_id: Some(42),
        branch: "main".into(),
        ref_name: "refs/heads/main".into(),
        old_oid: ZERO_SHA.into(),
        new_oid: new_sha.to_owned(),
        commits: {
            let (_, proof) = commit_proof();
            serde_json::from_value::<Vec<WorkspaceGitProofCommit>>(proof["commits"].clone()).unwrap()
        },
        shallow: false,
        credential_generation: 3,
        policy_revision: 7,
        provider_id: "cloudflare".into(),
        provider_service: "service.sandbox.cloudflare".into(),
        instance_id: "instance-1".into(),
        instance_generation: 1,
        boot_id: Some("boot-1".into()),
    }
}

#[test]
#[allow(clippy::too_many_lines)]
fn ordinary_intent_full_arms_permit_and_ask_publishes_pending_decision() {
    let host = CloudHost::new();
    let new_sha = configure_push_fixture(&host, false);
    host.enqueue_api(200, repo_response());
    host.enqueue_api(404, json!({"message": "Not Found"}));
    let request = push_intent(&new_sha);
    let armed = dispatch(
        &host,
        services::GITHUB,
        "cloud_push_intent",
        serde_json::to_value(&request).unwrap(),
    )
    .unwrap();
    assert_eq!(armed["status"], "armed");
    let arm = host
        .workspace_git_calls
        .lock()
        .unwrap()
        .iter()
        .find(|(method, _)| method == "arm_write")
        .map(|(_, input)| input.clone())
        .unwrap();
    assert_eq!(arm["invocation_id"], "giti_1");
    assert_eq!(arm["authorization"], "current_full_access");
    assert_eq!(arm["new_oid"], new_sha);

    let ask_host = CloudHost::new();
    let ask_sha = configure_push_fixture(&ask_host, true);
    ask_host.enqueue_api(200, repo_response());
    ask_host.enqueue_api(404, json!({"message": "Not Found"}));
    let mut ask_req = request;
    ask_req.new_oid = ask_sha;
    let pending = dispatch(
        &ask_host,
        services::GITHUB,
        "cloud_push_intent",
        serde_json::to_value(&ask_req).unwrap(),
    )
    .unwrap();
    assert_eq!(pending["status"], "pending");
    let request_id = pending["pending"]["request_id"].as_str().unwrap().to_owned();
    assert!(
        ask_host
            .workspace_git_calls
            .lock()
            .unwrap()
            .iter()
            .all(|(method, _)| method != "arm_write")
    );
    let stored: Value = ask_host
        .kv
        .lock()
        .unwrap()
        .get(&("github".into(), format!("write_request:{request_id}")))
        .unwrap()
        .clone();
    assert_eq!(stored["state"], "pending");
    let ask_sha = stored["op"]["source_sha"].as_str().unwrap().to_owned();
    ask_host.enqueue_api(200, repo_response());
    ask_host.enqueue_api(404, json!({"message": "Not Found"}));
    ask_host.enqueue_api(200, ref_response(&ask_sha));

    let resolved = dispatch(
        &ask_host,
        services::GITHUB,
        "resolve_decision",
        json!({"request_id": request_id, "action_id": "accept"}),
    )
    .unwrap();
    assert_eq!(resolved["ok"], true);
    let calls = ask_host.workspace_git_calls.lock().unwrap();
    let push = calls
        .iter()
        .find(|(method, _)| method == "push_exact")
        .map(|(_, input)| input.clone())
        .unwrap();
    assert_eq!(push["authorization"], "approved_once");
    assert_eq!(push["decision_id"], request_id);
    assert_eq!(push["write_request_id"], request_id);
    let stored: Value = ask_host
        .kv
        .lock()
        .unwrap()
        .get(&("github".into(), format!("write_request:{request_id}")))
        .unwrap()
        .clone();
    assert_eq!(stored["state"], "succeeded");
    assert!(stored["finish_marker"].is_string());
}

#[test]
#[allow(clippy::too_many_lines)]
fn ordinary_intent_ask_reject_issues_no_permit_and_requires_live_binding() {
    let host = CloudHost::new();
    let new_sha = configure_push_fixture(&host, true);
    host.enqueue_api(200, repo_response());
    host.enqueue_api(404, json!({"message": "Not Found"}));
    let request = CloudPushIntentReq {
        invocation_id: "giti_reject".into(),
        call_id: Some("call-reject".into()),
        ..push_intent(&new_sha)
    };
    let pending = dispatch(
        &host,
        services::GITHUB,
        "cloud_push_intent",
        serde_json::to_value(&request).unwrap(),
    )
    .unwrap();
    let request_id = pending["pending"]["request_id"].as_str().unwrap().to_owned();
    let rejected = dispatch(
        &host,
        services::GITHUB,
        "resolve_decision",
        json!({"request_id": request_id, "action_id": "reject"}),
    )
    .unwrap();
    assert_eq!(rejected["ok"], false);
    assert!(
        host.workspace_git_calls
            .lock()
            .unwrap()
            .iter()
            .all(|(method, _)| method != "push_exact" && method != "arm_write")
    );
    let stored: Value = host
        .kv
        .lock()
        .unwrap()
        .get(&("github".into(), format!("write_request:{request_id}")))
        .unwrap()
        .clone();
    assert_eq!(stored["state"], "rejected");
    assert!(stored["finish_marker"].is_string());

    let mut missing = request;
    missing.call_id = None;
    missing.turn_id = None;
    let error = dispatch(
        &host,
        services::GITHUB,
        "cloud_push_intent",
        serde_json::to_value(&missing).unwrap(),
    )
    .unwrap_err();
    assert_eq!(error.code, "push_requires_tool");
}

fn seed_dispatching(host: &CloudHost) -> (String, String) {
    let new_sha = configure_push_fixture(host, false);
    host.enqueue_api(200, repo_response());
    host.enqueue_api(404, json!({"message": "Not Found"}));
    let request = CloudPushIntentReq {
        invocation_id: "giti_finish".into(),
        kind: "user".into(),
        logical_session_id: "logical".into(),
        root_session_id: "root".into(),
        workspace_session_id: "root".into(),
        turn_id: Some(1),
        call_id: Some("call-finish".into()),
        external: false,
        binding_generation: 1,
        owner: "octocat".into(),
        repo: "demo".into(),
        repo_id: Some(42),
        branch: "main".into(),
        ref_name: "refs/heads/main".into(),
        old_oid: ZERO_SHA.into(),
        new_oid: new_sha.clone(),
        commits: {
            let (_, proof) = commit_proof();
            serde_json::from_value::<Vec<WorkspaceGitProofCommit>>(proof["commits"].clone()).unwrap()
        },
        shallow: false,
        credential_generation: 3,
        policy_revision: 7,
        provider_id: "cloudflare".into(),
        provider_service: "service.sandbox.cloudflare".into(),
        instance_id: "instance-1".into(),
        instance_generation: 1,
        boot_id: Some("boot-1".into()),
    };
    let armed = dispatch(
        host,
        services::GITHUB,
        "cloud_push_intent",
        serde_json::to_value(&request).unwrap(),
    )
    .unwrap();
    (armed["write_request_id"].as_str().unwrap().to_owned(), new_sha)
}

fn finish_request(host: &CloudHost, report: Value) -> Value {
    dispatch(
        host,
        services::GITHUB,
        "cloud_git_finish",
        json!({
            "invocation_id": "giti_finish",
            "kind": "user",
            "logical_session_id": "logical",
            "root_session_id": "root",
            "workspace_session_id": "root",
            "permits": [report]
        }),
    )
    .unwrap()
}

#[test]
#[allow(clippy::too_many_lines)]
fn cloud_git_finish_confirms_spent_failed_and_unknown_without_rearming() {
    let host = CloudHost::new();
    let (request_id, new_sha) = seed_dispatching(&host);
    host.enqueue_api(200, ref_response(&new_sha));
    let report = json!({
        "permit_id": "permit-1",
        "state": "claimed",
        "authorization": "current_full_access",
        "write_request_id": request_id,
        "binding_generation": 1,
        "credential_generation": 3,
        "policy_revision": 7,
        "owner": "octocat",
        "repo": "demo",
        "ref_name": "refs/heads/main",
        "old_oid": ZERO_SHA,
        "new_oid": new_sha
    });
    let finished = finish_request(&host, report.clone());
    assert_eq!(finished["permits"][0]["state"], "spent");
    assert_eq!(finished["permits"][0]["confirmed_sha"], new_sha);
    let stored: Value = host
        .kv
        .lock()
        .unwrap()
        .get(&("github".into(), format!("write_request:{request_id}")))
        .unwrap()
        .clone();
    assert_eq!(stored["state"], "succeeded");
    assert!(stored["finish_marker"].is_string());
    let mut spent_report = report;
    spent_report["state"] = json!("spent");
    let repeated = finish_request(&host, spent_report);
    assert_eq!(repeated["permits"][0]["state"], "spent");

    let mismatch_host = CloudHost::new();
    let (mismatch_request, _) = seed_dispatching(&mismatch_host);
    mismatch_host.enqueue_api(200, ref_response(OLD_SHA));
    let mismatch_report = json!({
        "permit_id": "permit-2", "state": "claimed", "authorization": "approved_once",
        "write_request_id": mismatch_request, "binding_generation": 1,
        "credential_generation": 3, "policy_revision": 7,
        "owner": "octocat", "repo": "demo", "ref_name": "refs/heads/main",
        "old_oid": OLD_SHA, "new_oid": NEW_SHA
    });
    let failed = finish_request(&mismatch_host, mismatch_report);
    assert_eq!(failed["permits"][0]["state"], "failed");
    let stored: Value = mismatch_host
        .kv
        .lock()
        .unwrap()
        .get(&("github".into(), format!("write_request:{mismatch_request}")))
        .unwrap()
        .clone();
    assert_eq!(stored["state"], "failed");

    let unknown_host = CloudHost::new();
    let (unknown_request, _) = seed_dispatching(&unknown_host);
    unknown_host.enqueue_api(200, ref_response("3333333333333333333333333333333333333333"));
    let unknown_report = json!({
        "permit_id": "permit-3", "state": "claimed", "authorization": "approved_once",
        "write_request_id": unknown_request, "binding_generation": 1,
        "credential_generation": 3, "policy_revision": 7,
        "owner": "octocat", "repo": "demo", "ref_name": "refs/heads/main",
        "old_oid": ZERO_SHA, "new_oid": NEW_SHA
    });
    let unknown = finish_request(&unknown_host, unknown_report);
    assert_eq!(unknown["permits"][0]["state"], "unknown");
    let stored: Value = unknown_host
        .kv
        .lock()
        .unwrap()
        .get(&("github".into(), format!("write_request:{unknown_request}")))
        .unwrap()
        .clone();
    assert_eq!(stored["state"], "failed");
    assert!(stored["result_summary"].as_str().unwrap().contains("unknown"));
}

#[test]
#[allow(clippy::too_many_lines)]
fn managed_cloud_push_ask_waits_for_approval_and_executes_once_on_accept() {
    let host = CloudHost::new();
    let new_sha = configure_push_fixture(&host, true);
    host.enqueue_api(200, repo_response());
    host.enqueue_api(404, json!({"message": "Not Found"}));
    let pending = cloud_invoke(&host, "github_push", json!({})).unwrap();
    let tool: nacho_contracts::tools::InvokeToolRes = serde_json::from_value(pending).unwrap();
    assert!(!tool.ok);
    let request_id = tool.pending.expect("pending approval").request_id;
    assert!(
        host.workspace_git_calls
            .lock()
            .unwrap()
            .iter()
            .all(|(method, _)| method != "push_exact")
    );
    let stored: Value = host
        .kv
        .lock()
        .unwrap()
        .get(&("github".into(), format!("write_request:{request_id}")))
        .unwrap()
        .clone();
    assert_eq!(stored["state"], "pending");
    host.enqueue_api(200, repo_response());
    host.enqueue_api(404, json!({"message": "Not Found"}));
    host.enqueue_api(200, ref_response(&new_sha));
    let resolved = dispatch(
        &host,
        services::GITHUB,
        "resolve_decision",
        json!({"request_id": request_id, "action_id": "always_accept"}),
    )
    .unwrap();
    assert_eq!(resolved["ok"], true);
    let calls = host.workspace_git_calls.lock().unwrap();
    let push = calls
        .iter()
        .find(|(method, _)| method == "push_exact")
        .map(|(_, input)| input.clone())
        .unwrap();
    assert_eq!(push["authorization"], "approved_once");
    assert_eq!(push["decision_id"], request_id);
    assert_eq!(
        calls.iter().filter(|(method, _)| method == "push_exact").count(),
        1
    );
    let stored: Value = host
        .kv
        .lock()
        .unwrap()
        .get(&("github".into(), format!("write_request:{request_id}")))
        .unwrap()
        .clone();
    assert_eq!(stored["state"], "succeeded");
}

fn grant_cloud_thread(host: &CloudHost) {
    let args = json!({"owner":"octocat","repo":"demo","title":"Start"});
    let pending = cloud_invoke(host, "github_create_issue", args).unwrap();
    let id = pending["pending"]["request_id"].as_str().unwrap();
    host.enqueue_api(201, json!({"number":1}));
    let result = dispatch(
        host,
        services::GITHUB,
        "resolve_decision",
        json!({
            "request_id":id,"action_id":"always_accept_thread"
        }),
    )
    .unwrap();
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(
        host.view.lock().unwrap().policy,
        GithubCloudWritePolicy::Ask
    );
}

#[test]
fn cloud_thread_grant_applies_to_tools_managed_push_and_ordinary_push_only_in_root() {
    let host = CloudHost::new();
    let sha = configure_push_fixture(&host, true);
    grant_cloud_thread(&host);
    host.enqueue_api(201, json!({"number":2}));
    let args = json!({"owner":"octocat","repo":"demo","title":"Follow up"});
    assert_eq!(
        cloud_invoke(&host, "github_create_issue", args).unwrap()["ok"],
        true
    );
    enqueue_managed_full(&host, &sha);
    let result = cloud_invoke(&host, "github_push", json!({})).unwrap();
    assert_eq!(result["ok"], true, "{result}");
    let mut req = push_intent(&sha);
    req.root_session_id = "logical".into();
    req.logical_session_id = "child".into();
    req.call_id = None;
    req.turn_id = None;
    host.enqueue_api(200, repo_response());
    host.enqueue_api(404, json!({}));
    let armed = dispatch(&host, services::GITHUB, "cloud_push_intent", json!(req)).unwrap();
    assert_eq!(armed["status"], "armed");
    for name in ["push_exact", "arm_write"] {
        let calls = host.workspace_git_calls.lock().unwrap();
        let (_, input) = calls.iter().find(|(m, _)| m == name).unwrap();
        assert_eq!(input["authorization"], "thread_grant");
    }
    req.root_session_id = "other".into();
    let err = dispatch(&host, services::GITHUB, "cloud_push_intent", json!(req)).unwrap_err();
    assert_eq!(err.code, "push_requires_tool");
    req.root_session_id = "logical".into();
    req.policy_revision += 1;
    host.configure_view(|v| v.policy_revision += 1);
    let err = dispatch(&host, services::GITHUB, "cloud_push_intent", json!(req)).unwrap_err();
    assert_eq!(err.code, "push_requires_tool");
}

#[test]
fn cloud_repo_full_access_and_read_only_override_ask_and_thread_approval() {
    let host = CloudHost::new();
    let sha = configure_push_fixture(&host, true);
    host.configure_view(|v| {
        v.repo_policies.push(GithubCloudRepoPolicy {
            owner: "OCTOCAT".into(),
            repo: "demo".into(),
            access: Some(GithubCloudWritePolicy::FullAccess),
            ..Default::default()
        })
    });
    enqueue_managed_full(&host, &sha);
    let pushed = cloud_invoke(&host, "github_push", json!({})).unwrap();
    assert_eq!(pushed["ok"], true, "{pushed}");
    assert_eq!(
        host.view.lock().unwrap().policy,
        GithubCloudWritePolicy::Ask
    );
    host.configure_view(|v| v.repo_policies[0].access = Some(GithubCloudWritePolicy::Ask));
    grant_cloud_thread(&host);
    let mut req = push_intent(&sha);
    req.root_session_id = "logical".into();
    host.configure_view(|v| v.repo_policies[0].protected_branches.push("main".into()));
    let err = dispatch(&host, services::GITHUB, "cloud_push_intent", json!(req)).unwrap_err();
    assert_eq!(err.code, "protected_branch");
    host.configure_view(|v| v.repo_policies[0].access = Some(GithubCloudWritePolicy::ReadOnly));
    let err = dispatch(&host, services::GITHUB, "cloud_push_intent", json!(req)).unwrap_err();
    assert_eq!(err.code, "github_read_only");
}

#[test]
fn cloud_clear_uses_revision_and_keeps_repository_rules() {
    let host = CloudHost::new();
    host.configure_view(|view| {
        view.policy = GithubCloudWritePolicy::Ask;
        view.repo_policies.push(GithubCloudRepoPolicy {
            owner: "octocat".into(),
            repo: "demo".into(),
            access: Some(GithubCloudWritePolicy::Ask),
            ..Default::default()
        });
    });
    grant_cloud_thread(&host);
    let clear = json!(UiActionReq {
        action_id: "cloud_clear_thread_grants".into(),
        service: services::GITHUB.into(),
        plugin_id: "nacho.github".into(),
        surface_id: "github-cloud-clear-threads".into(),
        payload: json!({"expected_policy_revision":7,"expected_generation":3,"policy":"ask"})
    });
    assert_eq!(
        dispatch(&host, services::GITHUB, "ui_action", clear.clone()).unwrap()["ok"],
        true
    );
    assert_eq!(
        dispatch(&host, services::GITHUB, "ui_action", clear).unwrap()["ok"],
        false
    );
    let view = host.view.lock().unwrap().clone();
    assert_eq!(view.policy_revision, 8);
    assert_eq!(view.policy, GithubCloudWritePolicy::Ask);
    assert_eq!(view.repo_policies.len(), 1);
    let args = json!({"owner":"octocat","repo":"demo","title":"Fresh approval"});
    let pending = cloud_invoke(&host, "github_create_issue", args).unwrap();
    assert!(pending["pending"]["request_id"].is_string());
}


#[test]
fn full_access_intent_allows_unbound_secondary_destination_and_respects_rules() {
    let host = CloudHost::new();
    let new_sha = configure_push_fixture(&host, false);
    let mut request = push_intent(&new_sha);
    request.root_session_id = "unbound".into();
    request.workspace_session_id = "unbound".into();
    request.logical_session_id = "unbound".into();
    request.binding_generation = 0;
    request.owner = "other".into();
    request.repo = "repo".into();
    request.repo_id = None;
    host.enqueue_api(
        200,
        json!({"id": 99, "full_name": "other/repo", "permissions": {"push": true}}),
    );
    host.enqueue_api(404, json!({"message": "Not Found"}));
    let armed = dispatch(
        &host,
        services::GITHUB,
        "cloud_push_intent",
        serde_json::to_value(&request).unwrap(),
    )
    .unwrap();
    assert_eq!(armed["status"], "armed");
    let arm = host
        .workspace_git_calls
        .lock()
        .unwrap()
        .iter()
        .find(|(method, _)| method == "arm_write")
        .map(|(_, input)| input.clone())
        .unwrap();
    assert_eq!(arm["owner"], "other");
    assert_eq!(arm["repo"], "repo");
    assert_eq!(arm["binding_generation"], 0);
    assert_eq!(arm["authorization"], "current_full_access");
    host.configure_view(|view| {
        view.repo_policies.push(GithubCloudRepoPolicy {
            owner: "other".into(),
            repo: "repo".into(),
            access: Some(GithubCloudWritePolicy::ReadOnly),
            ..Default::default()
        });
    });
    let denied = dispatch(
        &host,
        services::GITHUB,
        "cloud_push_intent",
        serde_json::to_value(&request).unwrap(),
    )
    .unwrap_err();
    assert_eq!(denied.code, "github_read_only");
}


#[test]
fn full_access_intent_arms_secondary_or_unbound_destination() {
    let host = CloudHost::new();
    let (new_sha, _) = commit_proof();
    let mut request = push_intent(&new_sha);
    request.owner = "octocat".into();
    request.repo = "other".into();
    request.repo_id = None;
    request.binding_generation = 0;
    host.enqueue_api(
        200,
        json!({"id": 99, "full_name": "octocat/other", "permissions": {"push": true}}),
    );
    host.enqueue_api(404, json!({"message": "Not Found"}));
    let armed = dispatch(
        &host,
        services::GITHUB,
        "cloud_push_intent",
        serde_json::to_value(&request).unwrap(),
    )
    .unwrap();
    assert_eq!(armed["status"], "armed");
    let calls = host.workspace_git_calls.lock().unwrap();
    let arm = calls
        .iter()
        .find(|(method, _)| method == "arm_write")
        .map(|(_, input)| input.clone())
        .unwrap();
    assert_eq!(arm["owner"], "octocat");
    assert_eq!(arm["repo"], "other");
    assert_eq!(arm["binding_generation"], 0);
    assert_eq!(arm["authorization"], "current_full_access");
}
