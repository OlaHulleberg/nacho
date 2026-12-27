#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Mutex;

use nacho_contracts::projects::{
    AddProjectReq, GitChangedFile, GitStatusRes, ListProjectsRes, LocalFsListRes, LocalFsReadRes,
};
use nacho_contracts::providers::{DetectEnvRes, ReadEnvKeyReq, ReadEnvKeyRes};
use nacho_contracts::services;
use nacho_contracts::storage::{KvDeleteReq, KvGetReq, KvGetRes, KvListReq, KvListRes, KvPutReq};
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture, decode, encode};

#[derive(Default)]
struct FakeHost {
    storage: Mutex<BTreeMap<(String, String), Value>>,
    emitted: Mutex<Vec<String>>,
    cwd: Option<String>,
    home: Option<String>,
    git: bool,
    missing_fs: bool,
}

impl FakeHost {
    fn new() -> Self {
        Self {
            storage: Mutex::new(BTreeMap::new()),
            emitted: Mutex::new(Vec::new()),
            cwd: Some("/work/nacho".to_owned()),
            home: Some("/home/tester".to_owned()),
            git: true,
            missing_fs: false,
        }
    }

    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        if matches!(service, services::GIT_LOCAL | services::FS_LOCAL) {
            assert!(!input["root"].as_str().unwrap().trim().is_empty());
        }
        match (service, method) {
            (services::GIT_LOCAL, "origin_url") if self.git => Ok(json!("git@HOST:org/Repo.git")),
            (services::STORAGE, "kv_get") => self.get(input),
            (services::STORAGE, "kv_put") => self.put(input),
            (services::STORAGE, "kv_delete") => self.delete(input),
            (services::STORAGE, "kv_list") => self.list(input),
            (services::ENV, "detect_providers") => self.detect(),
            (services::ENV, "read_env_key") => self.read_env(input),
            (services::GIT_LOCAL, "status") => self.status(),
            (services::FS_LOCAL, "list") if self.missing_fs => Err(HostError::new(
                "fs",
                format!(
                    "workspace directory not found: {}",
                    input["root"].as_str().unwrap_or_default()
                ),
            )),
            (services::FS_LOCAL, "list") => self.fs_list(),
            (services::FS_LOCAL, "read") => self.fs_read(),
            _ => Err(HostError::new("unknown", "unknown call")),
        }
    }

    fn get(&self, input: Value) -> Result<Value, HostError> {
        let request: KvGetReq = decode(input)?;
        let value = self
            .storage
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&(request.namespace, request.key))
            .cloned();
        encode(&KvGetRes { value })
    }

    fn put(&self, input: Value) -> Result<Value, HostError> {
        let request: KvPutReq = decode(input)?;
        self.storage
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert((request.namespace, request.key), request.value);
        Ok(Value::Null)
    }

    fn delete(&self, input: Value) -> Result<Value, HostError> {
        let request: KvDeleteReq = decode(input)?;
        self.storage
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&(request.namespace, request.key));
        Ok(Value::Null)
    }

    fn list(&self, input: Value) -> Result<Value, HostError> {
        let request: KvListReq = decode(input)?;
        let entries = self
            .storage
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .filter(|((namespace, key), _)| {
                namespace == &request.namespace && key.starts_with(&request.prefix)
            })
            .map(|((_, key), value)| nacho_contracts::storage::KvEntry {
                key: key.clone(),
                value: value.clone(),
            })
            .collect();
        encode(&KvListRes { entries })
    }

    fn detect(&self) -> Result<Value, HostError> {
        encode(&DetectEnvRes {
            detected: Vec::new(),
            cwd: self.cwd.clone(),
        })
    }

    fn read_env(&self, input: Value) -> Result<Value, HostError> {
        let request: ReadEnvKeyReq = decode(input)?;
        let value = match request.env_var.as_str() {
            "HOME" | "USERPROFILE" => self.home.clone(),
            _ => None,
        };
        encode(&ReadEnvKeyRes { value })
    }

    fn status(&self) -> Result<Value, HostError> {
        if !self.git {
            return Err(HostError::new("unavailable", "git service unavailable"));
        }
        encode(&GitStatusRes {
            is_repo: true,
            branch: Some("main".to_owned()),
            files: vec![GitChangedFile {
                path: "src/lib.rs".to_owned(),
                status: "M".to_owned(),
                additions: 3,
                deletions: 1,
            }],
            total_additions: 3,
            total_deletions: 1,
        })
    }

    fn fs_list(&self) -> Result<Value, HostError> {
        encode(&LocalFsListRes {
            entries: Vec::new(),
        })
    }

    fn fs_read(&self) -> Result<Value, HostError> {
        encode(&LocalFsReadRes {
            content: "contents".to_owned(),
            total_lines: 1,
        })
    }
}

impl Host for FakeHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        let result = self.handle(service, method, input);
        Box::pin(async move { result })
    }

    fn emit<'a>(&'a self, topic: &'a str, _data: Value) -> HostFuture<'a, Result<(), HostError>> {
        self.emitted
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(topic.to_owned());
        Box::pin(async { Ok(()) })
    }
}

fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    loop {
        if let std::task::Poll::Ready(value) = future.as_mut().poll(&mut context) {
            return value;
        }
    }
}

fn call(host: &FakeHost, method: &str, input: Value) -> Result<Value, HostError> {
    block_on(api::dispatch(host, services::PROJECTS, method, input))
}

fn list(host: &FakeHost) -> ListProjectsRes {
    decode(call(host, "list", Value::Null).unwrap()).unwrap()
}

fn add(host: &FakeHost, path: &str, name: Option<&str>) -> Value {
    call(
        host,
        "add",
        encode(&AddProjectReq {
            remote_url: None,
            path: path.to_owned(),
            name: name.map(str::to_owned),
        })
        .unwrap(),
    )
    .unwrap()
}

#[test]
fn removing_a_workspace_does_not_redirect_its_threads_to_another_folder() {
    let host = FakeHost::new();
    let one = add(&host, "/work/one", None);
    let two = add(&host, "/work/two", None);
    for (session, project) in [("a", &one), ("b", &one), ("c", &two)] {
        let bind = json!({"session_id": session, "project_id": project["id"]});
        call(&host, "bind_session", bind).unwrap();
    }
    let root = json!({"session_id":"b","root_path":"/work/one-copy"});
    call(&host, "set_session_root", root).unwrap();
    call(&host, "remove", json!({"project_id":one["id"]})).unwrap();

    let projects = list(&host);
    assert_eq!(projects.active_project_id.as_deref(), two["id"].as_str());
    for session in ["a", "b"] {
        let target = json!({"session_id": session});
        let response = call(&host, "get_session_project", target).unwrap();
        assert!(response["project"].is_null());
    }
    let bindings = call(&host, "list_session_projects", Value::Null).unwrap();
    assert_eq!(bindings["assignments"], json!({"c":two["id"]}));
}

#[test]
fn register_repository_without_a_checkout() {
    let host = FakeHost::new();
    for prefix in [
        "",
        "github.com/",
        "www.github.com/",
        "https://github.com/",
        "git@github.com:",
        "ssh://git@github.com/",
    ] {
        let url = format!(" {prefix}Org/a_b-1.x.git ");
        let result = call(&host, "register", json!({"path":"","remote_url":url})).unwrap();
        assert_eq!(result["root_path"], "");
        assert_eq!(result["remote_url"], "https://github.com/Org/a_b-1.x");
    }
    assert_eq!(list(&host).projects.len(), 1);
}

#[test]
fn reject_invalid_repository_inputs() {
    let host = FakeHost::new();
    for input in [
        "",
        " ",
        "a/b c",
        "a/b\0c",
        "a/b/c",
        "a/b/tree/main",
        "a/.",
        "../b",
        "a/..",
        "/b",
        "a/",
        "a/.git",
        "a/b?q",
        "a/b#ref",
        "a/b%",
        "gitlab.com/a/b",
        "https://github.com.evil/a/b",
        "https://user:pass@github.com/a/b",
        "http://github.com/a/b",
        &format!("a/{}", "x".repeat(101)),
        &format!("{}/b", "x".repeat(101)),
    ] {
        let error = call(&host, "register", json!({"path":"","remote_url":input})).unwrap_err();
        assert_eq!(error.code, "invalid_repo", "{input}");
    }
}
