#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Mutex;

use nacho_contracts::exec::{ComputeTier, ExecBackendHint, ExecRequest};
use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::sandbox::{RegisterSandboxReq, SandboxExecReq, SandboxExecRes};
use nacho_contracts::services;
use nacho_contracts::storage::{KvDeleteReq, KvGetReq, KvGetRes, KvPutReq};
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture, block_on, encode};
use crate::manifest::SERVICE;

#[path = "../../boat-client/tests/support/mod.rs"]
mod support;

#[derive(Default)]
struct FakeHost {
    logs: support::Logs,
    labels: Mutex<Value>,
    kv: Mutex<BTreeMap<(String, String), Value>>,
    registered: Mutex<Vec<RegisterSandboxReq>>,
    http_log: Mutex<Vec<(String, String)>>,
    http_bodies: Mutex<Vec<(String, String, Option<Value>)>>,
    once_method_override: Mutex<Option<(String, String, u16, String)>>,
    workspace_files: Mutex<BTreeMap<String, String>>,
    sandbox_type: Mutex<Option<String>>,
    sandbox_archive_after: Mutex<Option<String>>,
    git_access: Mutex<Option<nacho_contracts::workspace_git::WorkspaceGitAccessRes>>,
}

impl FakeHost {
    fn override_method_once(&self, method: &str, path_suffix: &str, status: u16, body: &str) {
        *self.once_method_override.lock().unwrap() = Some((
            method.to_owned(),
            path_suffix.to_owned(),
            status,
            body.to_owned(),
        ));
    }

    fn list_response(&self) -> Result<Value, HostError> {
        let labels = self.labels.lock().unwrap().clone();
        let rows = if labels.is_null() {
            json!([])
        } else {
            json!([{"id":"bx_test_1","labels":labels}])
        };
        encode(&HttpResponse {
            status: 200,
            headers: BTreeMap::new(),
            body: json!({"sandboxes":rows}).to_string(),
        })
    }

    fn handle_http(&self, input: Value) -> Result<Value, HostError> {
        let req: HttpRequest = serde_json::from_value(input).unwrap();
        let parsed_body: Option<Value> = req
            .body
            .as_deref()
            .and_then(|b| serde_json::from_str(b).ok());
        self.http_log
            .lock()
            .unwrap()
            .push((req.method.clone(), req.url.clone()));
        self.http_bodies.lock().unwrap().push((
            req.method.clone(),
            req.url.clone(),
            parsed_body.clone(),
        ));
        if let Some(resp) = self.matched_override(&req) {
            return encode(&resp);
        }
        if req.url.ends_with("/sandboxes") {
            if req.method == "GET" {
                return self.list_response();
            }
            *self.labels.lock().unwrap() = parsed_body.as_ref().unwrap()["labels"].clone();
        }
        let is_sizing_call = req.method == "POST"
            && (req.url.ends_with("/sandboxes") || req.url.ends_with("/resume"));
        if is_sizing_call
            && let Some(t) = parsed_body
                .as_ref()
                .and_then(|b| b.get("type"))
                .and_then(Value::as_str)
        {
            *self.sandbox_type.lock().unwrap() = Some(t.to_owned());
        }
        let current_type = self
            .sandbox_type
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| "small".to_owned());
        let archive_after = self.sandbox_archive_after.lock().unwrap().clone();
        let mut body = mock_http_body(&req, &current_type, archive_after.as_deref());
        if let Some(row) = body.get_mut("sandbox") {
            row["labels"] = self.labels.lock().unwrap().clone();
        }
        encode(&HttpResponse {
            status: 200,
            headers: BTreeMap::new(),
            body: body.to_string(),
        })
    }

    fn matched_override(&self, req: &HttpRequest) -> Option<HttpResponse> {
        let mut once = self.once_method_override.lock().unwrap();
        if let Some((method, suffix, status, resp_body)) = once.as_ref()
            && req.method == *method
            && req.url.ends_with(suffix.as_str())
        {
            let resp = HttpResponse {
                status: *status,
                headers: BTreeMap::new(),
                body: resp_body.clone(),
            };
            *once = None;
            return Some(resp);
        }
        None
    }

    fn handle_storage(&self, method: &str, input: Value) -> Result<Value, HostError> {
        match method {
            "log_read" | "log_append" => self.logs.call(method, input),
            "kv_get" => {
                let req: KvGetReq = serde_json::from_value(input).unwrap();
                let value = self
                    .kv
                    .lock()
                    .unwrap()
                    .get(&(req.namespace, req.key))
                    .cloned();
                encode(&KvGetRes { value })
            }
            "kv_compare_put" => {
                let req: nacho_contracts::storage::KvComparePutReq =
                    serde_json::from_value(input).unwrap();
                let key = (req.write.namespace, req.write.key);
                let mut kv = self.kv.lock().unwrap();
                if kv.get(&key) != req.expected.as_ref() {
                    return Ok(json!(false));
                }
                kv.insert(key, req.write.value);
                Ok(json!(true))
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
            other => Err(HostError::new("unknown_method", other)),
        }
    }
}

impl Host for FakeHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        let out = match (service, method) {
            (services::STORAGE, _) => self.handle_storage(method, input),
            (services::HTTP, "request") => self.handle_http(input),
            (services::SANDBOXES, "register") => {
                let req: RegisterSandboxReq = serde_json::from_value(input).unwrap();
                self.registered.lock().unwrap().push(req);
                Ok(Value::Null)
            }
            (services::SANDBOXES, "unregister") => Ok(Value::Null),
            (services::WORKSPACE_GIT, "begin_git") => {
                let access = self.git_access.lock().unwrap().clone();
                match access {
                    Some(access) => encode(&access),
                    None => Err(HostError::new("service_not_found", "no workspace git")),
                }
            }
            (services::WORKSPACE_GIT, "finish_git") => {
                encode(&nacho_contracts::workspace_git::WorkspaceGitAccessRes::default())
            }
            (services::WORKSPACE, "fingerprints") => {
                let files = self
                    .workspace_files
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|(path, content)| {
                        (
                            path.clone(),
                            nacho_contracts::workspace::FileFingerprint {
                                sha256: nacho_boat_client::ownership::digest(content.as_bytes()),
                                size: content.len(),
                            },
                        )
                    })
                    .collect();
                encode(&nacho_contracts::workspace::FileFingerprintsRes { files })
            }
            (services::WORKSPACE, "read_files") => {
                let req: nacho_contracts::workspace::ReadFilesReq =
                    serde_json::from_value(input).unwrap();
                let store = self.workspace_files.lock().unwrap();
                let files = req
                    .paths
                    .into_iter()
                    .filter_map(|path| store.get(&path).map(|content| (path, content.clone())))
                    .collect();
                encode(&nacho_contracts::workspace::ReadFilesRes { files })
            }
            _ => Err(HostError::new(
                "unknown_method",
                format!("{service}.{method}"),
            )),
        };
        Box::pin(async move { out })
    }

    fn emit<'a>(&'a self, _topic: &'a str, _data: Value) -> HostFuture<'a, Result<(), HostError>> {
        Box::pin(async { Ok(()) })
    }
}

fn tier_exec_req(session_id: &str, compute_tier: Option<ComputeTier>) -> SandboxExecReq {
    SandboxExecReq {
        exec: ExecRequest {
            session_id: session_id.to_owned(),
            code: "cargo build".to_owned(),
            language: "shell".to_owned(),
            workspace_files: BTreeMap::new(),
            workspace_deferred: false,
            backend: ExecBackendHint::Container,
            compute_tier,
            timeout_ms: 30_000,
            hydration: None,
            logical_session_id: None,
            invocation: None,
            git_handle: None,
        },
        cwd: String::new(),
        env_vars: BTreeMap::new(),
        pending_deletes: Vec::new(),
        synced_hashes: BTreeMap::new(),
        now_ms: None,
        git_handle: None,
    }
}

fn mock_http_body(req: &HttpRequest, current_type: &str, archive_after: Option<&str>) -> Value {
    if req.url.ends_with("/limits") {
        json!({
            "ok": true,
            "canStart": true,
            "activeSandboxes": 1,
            "maxActiveSandboxes": 100,
            "sandboxPlanKey": "box_20",
            "sandboxPlanDollars": 20,
            "planIncluded": {
                "vmHours": 555.56,
                "vmHoursRemaining": 400.0,
                "periodEnd": "2027-01-01T00:00:00.000Z"
            },
            "starts": {
                "day": { "limit": 150, "used": 5, "remaining": 145 }
            }
        })
    } else if (req.method == "POST" && req.url.ends_with("/sandboxes"))
        || (req.method == "GET" && req.url.contains("/sandboxes/bx_test_1"))
        || (req.method == "PATCH" && req.url.contains("/sandboxes/bx_test_1"))
    {
        let mut sandbox = json!({
            "id": "bx_test_1",
            "state": "ready",
            "type": current_type
        });
        if let Some(ts) = archive_after
            && let Some(obj) = sandbox.as_object_mut()
        {
            obj.insert("archiveAfter".to_owned(), Value::String(ts.to_owned()));
        }
        json!({ "ok": true, "sandbox": sandbox })
    } else if req.url.ends_with("/commands") {
        json!({
            "ok": true,
            "exitCode": 0,
            "stdout": "hello from boat\n",
            "stderr": "",
            "timedOut": false,
            "startedAt": "2026-12-09T20:00:00Z",
            "finishedAt": "2026-12-09T20:01:00Z"
        })
    } else {
        json!({ "ok": true })
    }
}

fn run_tier_exec(
    host: &FakeHost,
    session_id: &str,
    compute_tier: Option<ComputeTier>,
) -> SandboxExecRes {
    let req = tier_exec_req(session_id, compute_tier);
    serde_json::from_value(
        block_on(api::dispatch(host, SERVICE, "exec", encode(&req).unwrap())).unwrap(),
    )
    .unwrap()
}

fn git_helper_env(version: &str) -> BTreeMap<String, String> {
    let base = format!("/tmp/nacho-git/{version}");
    [
        ("NACHO_GIT_CAPABILITY", format!("ngit1_{}", "a".repeat(64))),
        ("NACHO_GIT_HELPER_PATH", format!("{base}/git_access.py")),
        (
            "NACHO_GIT_PROXY_BASE",
            "https://worker.example/git/v1/do".to_owned(),
        ),
        (
            "NACHO_GIT_CANONICAL_URL",
            "https://github.com/owner/repo.git".to_owned(),
        ),
        (
            "NACHO_GH_PROXY_BASE",
            "https://worker.example/gh/v1/do".to_owned(),
        ),
        ("GIT_CONFIG_SYSTEM", format!("{base}/gitconfig")),
        ("NACHO_GIT_USER_NAME", "Cloud User".to_owned()),
        ("NACHO_GIT_USER_EMAIL", "cloud@example.com".to_owned()),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_owned(), value))
    .collect()
}

fn uploaded_files(bodies: &[(String, String, Option<Value>)]) -> BTreeMap<String, String> {
    bodies
        .iter()
        .filter(|(method, url, _)| method == "PUT" && url.ends_with("/files"))
        .filter_map(|(_, _, body)| {
            let body = body.as_ref()?;
            Some((
                body["path"].as_str()?.to_owned(),
                body["content"].as_str()?.to_owned(),
            ))
        })
        .collect()
}

fn posted_commands(bodies: &[(String, String, Option<Value>)]) -> Vec<String> {
    bodies
        .iter()
        .filter(|(method, url, _)| method == "POST" && url.ends_with("/commands"))
        .filter_map(|(_, _, body)| body.as_ref()?.get("command")?.as_str().map(str::to_owned))
        .collect()
}

fn bootstrap_files(commands: &[String]) -> BTreeMap<String, (u32, String)> {
    let mut files = BTreeMap::new();
    for command in commands {
        let Some((_, rest)) = command.split_once("<<'NACHO_BOOTSTRAP_EOF'\n") else {
            continue;
        };
        let Some((json_line, _)) = rest.split_once("\nNACHO_BOOTSTRAP_EOF") else {
            continue;
        };
        let payload: Value = serde_json::from_str(json_line).unwrap();
        for entry in payload["files"].as_array().unwrap() {
            let path = entry[0].as_str().unwrap().to_owned();
            let mode = entry[1].as_u64().unwrap() as u32;
            let content = entry[2].as_str().unwrap().to_owned();
            files.insert(path, (mode, content));
        }
    }
    files
}

fn assert_helper_files(files: &BTreeMap<String, (u32, String)>, base: &str) {
    let (wrapper_mode, wrapper) = files.get(&format!("{base}/bin/git")).unwrap();
    assert_eq!(*wrapper_mode, 0o700);
    assert!(wrapper.contains("core.hooksPath"), "{wrapper}");
    assert!(wrapper.contains("git-remote"), "{wrapper}");
    let (hook_mode, hook) = files.get(&format!("{base}/hooks/pre-push")).unwrap();
    assert_eq!(*hook_mode, 0o700);
    assert!(hook.contains("local_hooks"), "{hook}");
    assert!(hook.contains("NACHO_GIT_SKIP_INTENT"), "{hook}");
    assert!(files.contains_key(&format!("{base}/bin/git-remote")));
    let (_, gitconfig) = files.get(&format!("{base}/gitconfig")).unwrap();
    assert!(gitconfig.contains("Cloud User"), "{gitconfig}");
    assert!(gitconfig.contains("autoSetupRemote = true"), "{gitconfig}");
    let (_, globalconfig) = files.get(&format!("{base}/globalconfig")).unwrap();
    assert!(globalconfig.contains("cloud@example.com"), "{globalconfig}");
    assert_eq!(files.get("/tmp/nacho-gh/config/config.yml").unwrap().0, 0o600);
    assert_eq!(files.get("/tmp/nacho-gh/bridge.mjs").unwrap().0, 0o600);
    assert_eq!(files.get("/tmp/nacho-gh/start.py").unwrap().0, 0o600);
    assert_eq!(files.get("/tmp/nacho-gh/bin/gh").unwrap().0, 0o700);
}

fn assert_helper_commands(commands: &[String], base: &str) {
    let bootstrap_count = commands
        .iter()
        .filter(|command| command.contains("NACHO_BOOTSTRAP_EOF"))
        .count();
    assert_eq!(bootstrap_count, 1);
    let user_command = commands
        .iter()
        .find(|command| command.contains("git push -u origin feature"))
        .unwrap();
    assert!(
        user_command.contains(&format!(
            "export PATH=\"{base}/bin:/tmp/nacho-gh/bin:$PATH\""
        )),
        "{user_command}"
    );
    assert!(
        user_command.contains("/tmp/nacho-gh/endpoint"),
        "{user_command}"
    );
    assert!(user_command.contains("start.py"), "{user_command}");
}

#[test]
fn boat_exec_installs_push_wrapper_chained_hook_and_gh_bridge() {
    let host = FakeHost::default();
    let _ = block_on(api::dispatch(
        &host,
        SERVICE,
        "set_api_key",
        json!({ "api_key": "boat_secret_123" }),
    ))
    .unwrap();
    let version = "boat-git-test";
    let base = format!("/tmp/nacho-git/{version}");
    *host.git_access.lock().unwrap() = Some(
        nacho_contracts::workspace_git::WorkspaceGitAccessRes {
            remote_url: Some("https://worker.example/git/v1/do/owner/repo.git".to_owned()),
            env: git_helper_env(version),
            helper_version: version.to_owned(),
            helper_source: "print('ok')\n".to_owned(),
            ..Default::default()
        },
    );
    let mut req = tier_exec_req("sess-git", None);
    req.exec.code = "git push -u origin feature".to_owned();
    req.git_handle = Some("handle-1".to_owned());
    let res: SandboxExecRes = serde_json::from_value(
        block_on(api::dispatch(&host, SERVICE, "exec", encode(&req).unwrap())).unwrap(),
    )
    .unwrap();
    assert_eq!(res.result.exit_code, 0);
    let bodies = host.http_bodies.lock().unwrap().clone();
    let uploaded = uploaded_files(&bodies);
    assert!(uploaded.keys().all(|path| !path.starts_with("/tmp/nacho-git/") && !path.starts_with("/tmp/nacho-gh/")));
    let commands = posted_commands(&bodies);
    let files = bootstrap_files(&commands);
    assert_helper_files(&files, &base);
    assert_helper_commands(&commands, &base);
}

#[test]
fn hot_session_exec_skips_get_and_patch_and_recovers_on_stale_404() {
    let host = FakeHost::default();
    let _ = block_on(api::dispatch(
        &host,
        SERVICE,
        "set_api_key",
        json!({ "api_key": "boat_secret_123" }),
    ))
    .unwrap();
    *host.sandbox_archive_after.lock().unwrap() = Some("2099-01-01T00:00:00Z".to_owned());
    let first = run_tier_exec(&host, "sess-hot", None);
    assert_eq!(first.result.exit_code, 0);

    host.http_log.lock().unwrap().clear();
    let second = run_tier_exec(&host, "sess-hot", None);
    assert_eq!(second.result.exit_code, 0);
    let hot_log = host.http_log.lock().unwrap().clone();
    assert_eq!(hot_log.len(), 1, "expected only POST /commands, got {hot_log:?}");
    assert_eq!(hot_log[0].0, "POST");
    assert!(hot_log[0].1.ends_with("/commands"));

    host.http_log.lock().unwrap().clear();
    host.override_method_once("POST", "/commands", 404, "sandbox archived");
    let recovered = run_tier_exec(&host, "sess-hot", None);
    assert_eq!(recovered.result.exit_code, 0);
    let recovery_log = host.http_log.lock().unwrap().clone();
    assert!(recovery_log.iter().any(|(m, u)| m == "GET" && u.ends_with("/sandboxes/bx_test_1")));
    assert_eq!(
        recovery_log
            .iter()
            .filter(|(m, u)| m == "POST" && u.ends_with("/commands"))
            .count(),
        2
    );
}

#[test]
fn deferred_small_sync_inlines_files_without_chunk_upload() {
    let host = FakeHost::default();
    let _ = block_on(api::dispatch(
        &host,
        SERVICE,
        "set_api_key",
        json!({ "api_key": "boat_secret_123" }),
    ))
    .unwrap();
    *host.sandbox_archive_after.lock().unwrap() = Some("2099-01-01T00:00:00Z".to_owned());
    host.workspace_files
        .lock()
        .unwrap()
        .insert("src/main.rs".to_owned(), "fn main() {}\n".to_owned());
    let mut req = tier_exec_req("sess-inline", None);
    req.exec.workspace_deferred = true;
    let res: SandboxExecRes = serde_json::from_value(
        block_on(api::dispatch(&host, SERVICE, "exec", encode(&req).unwrap())).unwrap(),
    )
    .unwrap();
    assert_eq!(res.result.exit_code, 0);
    let bodies = host.http_bodies.lock().unwrap().clone();
    let files = uploaded_files(&bodies);
    assert_eq!(files.len(), 1, "expected single inline manifest upload, got {:?}", files.keys());
    let manifest: Value = serde_json::from_str(files.values().next().unwrap()).unwrap();
    assert_eq!(manifest["files"]["src/main.rs"], json!("fn main() {}\n"));
    assert_eq!(manifest["chunks"], json!([]));
}
