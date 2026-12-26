#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;

use nacho_contracts::github::{
    GithubAuthMode, GithubAuthorityApiReq, GithubAuthoritySetPolicyReq, GithubCloudAccountView,
    GithubCloudWritePolicy,
};
use nacho_contracts::services;
use nacho_contracts::storage::{
    KvComparePutReq, KvDeleteReq, KvGetReq, KvGetRes, KvListReq, KvListRes, KvPutReq,
};
use base64::Engine as _;
use nacho_contracts::tools::InvokeToolReq;
use sha1::{Digest, Sha1};
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture};

struct CloudHost {
    kv: Mutex<BTreeMap<(String, String), Value>>,
    sessions: Mutex<BTreeMap<String, Value>>,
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
            sessions: Mutex::new(BTreeMap::new()),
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
            services::AUTOMATIONS if method == "apply_listener" => Ok(json!({"applied":true})),
            services::WORKSPACE_GIT => self.workspace_git(method, input),
            services::STORAGE => self.storage(method, input),
            services::TOOLS | "service.ui.shell" | services::ACCOUNTS | services::DECISIONS => {
                Ok(Value::Null)
            }
            services::SESSION if method == "get_session" => {
                let id = input["id"].as_str().unwrap_or_default();
                let session = self
                    .sessions
                    .lock()
                    .unwrap()
                    .get(id)
                    .cloned()
                    .unwrap_or(Value::Null);
                Ok(json!({"session": session}))
            }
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

const ZERO_SHA: &str = "0000000000000000000000000000000000000000";

#[test]
fn executable_listener_requires_fresh_approval_except_in_full_access() {
    for mode in ["supervised", "auto_accept_edits", "auto", "full_access"] {
        let host = CloudHost::new();
        for action in ["listener_create", "listener_update"] {
            let input = json!({
                "session_id":"root","tool_name":action,
                "arguments":{"action":action,"session":"root","permission_mode":mode,
                    "config":{"repository":"octocat/demo","events":["push"],"code":"return 1"}}
            });
            let result = block_on(api::dispatch_with_caller(&host, Some("nacho.automations"),
                services::GITHUB, "submit_listener", input)).unwrap();
            assert_eq!(result["pending"].is_object(), mode != "full_access", "{result}");
            if let Some(id) = result["pending"]["request_id"].as_str() {
                let approved = block_on(crate::write::decide(&host,id,crate::write::Decision::Accept)).unwrap();
                assert!(approved.ok, "{}", approved.summary);
            } else {
                assert_eq!(result["ok"], true, "{result}");
            }
        }
    }
}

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

#[test]
#[allow(clippy::too_many_lines)]
fn sandboxed_subagent_push_proves_and_pushes_against_child_workspace() {
    let host = CloudHost::new();
    let new_sha = configure_push_fixture(&host, true);
    host.sessions.lock().unwrap().insert(
        "sub-sandbox".into(),
        json!({
            "id": "sub-sandbox",
            "title": "Worker",
            "kind": "subagent",
            "parent_session_id": "root"
        }),
    );
    host.sessions.lock().unwrap().insert(
        "root".into(),
        json!({"id": "root", "title": "Root", "kind": "root"}),
    );
    host.workspace_git_info.lock().unwrap()["workspace_session_id"] = json!("sub-sandbox");
    host.enqueue_api(200, repo_response());
    host.enqueue_api(404, json!({"message": "Not Found"}));
    let pending = dispatch(
        &host,
        services::GITHUB,
        "invoke_tool",
        json!(InvokeToolReq {
            session_id: "sub-sandbox".into(),
            tool_name: "github_push".into(),
            arguments: json!({}),
            invocation: Some(nacho_contracts::tools::ToolInvocation {
                turn_id: Some(1),
                call_id: Some("call-sub-push".into()),
                external: false,
            }),
        }),
    )
    .unwrap();
    let tool: nacho_contracts::tools::InvokeToolRes = serde_json::from_value(pending).unwrap();
    let request_id = tool.pending.expect("pending approval").request_id;
    host.enqueue_api(200, repo_response());
    host.enqueue_api(404, json!({"message": "Not Found"}));
    host.enqueue_api(200, ref_response(&new_sha));
    let resolved = dispatch(
        &host,
        services::GITHUB,
        "resolve_decision",
        json!({"request_id": request_id, "action_id": "accept"}),
    )
    .unwrap();
    assert_eq!(resolved["ok"], true);
    let calls = host.workspace_git_calls.lock().unwrap();
    let infos: Vec<&Value> = calls
        .iter()
        .filter(|(method, _)| method == "info")
        .map(|(_, input)| input)
        .collect();
    assert_eq!(infos.len(), 2);
    for info in infos {
        assert_eq!(info["session_id"], "sub-sandbox");
        assert_eq!(info["root_session_id"], "root");
    }
    let proofs: Vec<&Value> = calls
        .iter()
        .filter(|(method, _)| method == "prove")
        .map(|(_, input)| input)
        .collect();
    assert_eq!(proofs.len(), 2);
    for proof in proofs {
        assert_eq!(proof["session_id"], "sub-sandbox");
        assert_eq!(proof["root_session_id"], "root");
    }
    let push = calls
        .iter()
        .find(|(method, _)| method == "push_exact")
        .map(|(_, input)| input)
        .unwrap();
    assert_eq!(push["session_id"], "sub-sandbox");
    assert_eq!(push["workspace_session_id"], "sub-sandbox");
    assert_eq!(push["root_session_id"], "root");
}
