use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Mutex;

use nacho_contracts::exec::{ExecRequest, ExecResult};
use nacho_contracts::services;
use nacho_contracts::storage::{KvGetReq, KvGetRes, KvPutReq};
use serde_json::{Value, json};

use crate::api::dispatch;
use crate::host::{Host, HostError, HostFuture, decode, encode};

#[derive(Default)]
struct FakeHost {
    store: Mutex<BTreeMap<(String, String), Value>>,
    exec: Mutex<Option<ExecResult>>,
    workspace: Mutex<BTreeMap<String, String>>,
    last_exec_req: Mutex<Option<ExecRequest>>,
    legacy_exec: bool,
}

impl FakeHost {
    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match (service, method) {
            (services::STORAGE, "kv_get") => self.get(input),
            (services::STORAGE, "kv_put") => self.put(input),
            (services::STORAGE, "kv_delete") => self.delete(input),
            (services::STORAGE, "kv_list_sizes") => self.list_sizes(input),
            (services::EXEC, "workspace") if self.legacy_exec => {
                Err(HostError::new("unknown_method", "unknown exec method: workspace"))
            }
            (services::EXEC, "workspace") => self.workspace_request(decode(input)?),
            (services::EXEC, "exec") => self.exec(input),
            _ => Err(HostError::new("unknown", "unknown method")),
        }
    }

    fn delete(&self, input: Value) -> Result<Value, HostError> {
        let req: nacho_contracts::storage::KvDeleteReq = decode(input)?;
        self.store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&(req.namespace, req.key));
        Ok(Value::Null)
    }

    fn list_sizes(&self, input: Value) -> Result<Value, HostError> {
        let req: nacho_contracts::storage::KvListSizesReq = decode(input)?;
        let entries = self
            .store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .filter(|((ns, key), _)| *ns == req.namespace && key.starts_with(&req.prefix))
            .filter_map(|((_, key), value)| {
                value
                    .as_str()
                    .map(|text| nacho_contracts::storage::KvEntrySize {
                        key: key.clone(),
                        size_bytes: text.len(),
                    })
            })
            .collect();
        encode(&nacho_contracts::storage::KvListSizesRes {
            entries,
            next: None,
        })
    }

    fn get(&self, input: Value) -> Result<Value, HostError> {
        let request: KvGetReq = decode(input)?;
        let key = (request.namespace, request.key);
        let value = self
            .store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&key)
            .cloned();
        encode(&KvGetRes { value })
    }

    fn put(&self, input: Value) -> Result<Value, HostError> {
        let request: KvPutReq = decode(input)?;
        self.store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert((request.namespace, request.key), request.value);
        Ok(Value::Null)
    }

    fn workspace_request(
        &self,
        req: nacho_contracts::exec::ExecWorkspaceReq,
    ) -> Result<Value, HostError> {
        let mut files = self.workspace.lock().unwrap_or_else(|e| e.into_inner());
        let mut response = nacho_contracts::exec::ExecWorkspaceRes::default();
        match req.op.as_str() {
            "snapshot" => response.files = files.clone(),
            "read_file" => response.content = req.path.and_then(|key| files.get(&key).cloned()),
            "commit" => {
                for key in req.files.keys().chain(&req.deleted_files) {
                    if nacho_contracts::workspace::normalize_workspace_path(key).is_none() {
                        return Err(HostError::new("invalid_path", key));
                    }
                    let desired = req.files.get(key);
                    if req.expected_hashes.contains_key(key)
                        && files.contains_key(key)
                        && files.get(key) != desired
                    {
                        continue;
                    }
                    if let Some(text) = desired {
                        files.insert(key.clone(), text.clone());
                        response.modified.push(key.clone());
                    } else {
                        files.remove(key);
                        response.deleted.push(key.clone());
                    }
                }
            }
            _ => return Err(HostError::new("unknown_method", &req.op)),
        }
        encode(&response)
    }

    fn exec(&self, input: Value) -> Result<Value, HostError> {
        let request: ExecRequest = decode(input)?;
        assert!(request.workspace_files.is_empty());
        *self
            .last_exec_req
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(request);
        let result = self
            .exec
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
            .unwrap_or_else(empty_exec);
        encode(&result)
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
}

fn empty_exec() -> ExecResult {
    ExecResult {
        workspace_epoch: None,
        workspace_head_seq: None,
        workspace_committed: false,
        stdout: String::new(),
        stderr: String::new(),
        exit_code: 0,
        file_changes: BTreeMap::new(),
        deleted_files: Vec::new(),
        backend_used: "isolate".to_owned(),
        pending: None,
    }
}

fn host_with_exec(changes: BTreeMap<String, String>, deleted: Vec<String>) -> FakeHost {
    let host = FakeHost::default();
    let result = ExecResult {
        file_changes: changes,
        deleted_files: deleted,
        ..empty_exec()
    };
    *host.exec.lock().unwrap_or_else(|error| error.into_inner()) = Some(result);
    host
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

fn call(host: &FakeHost, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
    block_on(dispatch(host, service, method, input))
}

#[test]
fn run_rejects_unsafe_changes() {
    let host = host_with_exec(
        BTreeMap::from([("../escape.txt".to_owned(), "x".to_owned())]),
        Vec::new(),
    );
    let run = json!({"session_id": "s", "code": "print(1)"});
    assert!(call(&host, services::CODEMODE, "run", run).is_err());
}

#[test]
fn committed_result_reports_paths_without_replaying_changes() -> Result<(), HostError> {
    let host = FakeHost::default();
    *host.exec.lock().unwrap_or_else(|e| e.into_inner()) = Some(ExecResult {
        workspace_committed: true,
        file_changes: BTreeMap::from([("a".into(), "old".into())]),
        deleted_files: vec!["b".into()],
        ..empty_exec()
    });
    let run = json!({"session_id":"s","code":"true"});
    let result = call(&host, services::CODEMODE, "run", run)?;
    assert_eq!(result["files_modified"], json!(["a"]));
    assert_eq!(result["files_deleted"], json!(["b"]));
    assert!(
        host.store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    );
    Ok(())
}

#[test]
fn workspace_commit_forwards_guarded_changes() -> Result<(), HostError> {
    let host = FakeHost::default();
    let initial = json!({"session_id":"s","files":{"a":"edit","b":"edit","c":"same"}});
    call(&host, services::WORKSPACE, "commit", initial)?;
    let guarded = json!({
        "session_id":"s","files":{"a":"vm","c":"same","d":"new"},
        "deleted_files":["b","absent"],
        "expected_hashes":{"a":null,"b":"stale","c":null,"d":null,"absent":"old"}
    });
    let report = call(&host, services::WORKSPACE, "commit", guarded)?;
    assert_eq!(report["modified"], json!(["c", "d"]));
    assert_eq!(report["deleted"], json!(["absent"]));
    for path in ["a", "b"] {
        let read = json!({"session_id":"s","path":path});
        assert_eq!(
            call(&host, services::WORKSPACE, "read_file", read)?["content"],
            "edit"
        );
    }
    Ok(())
}

#[test]
fn workspace_falls_back_to_storage_when_exec_workspace_is_missing() -> Result<(), HostError> {
    let host = FakeHost {
        legacy_exec: true,
        ..FakeHost::default()
    };
    call(
        &host,
        services::WORKSPACE,
        "write_file",
        json!({"session_id": "s", "path": "notes.md", "content": "hello"}),
    )?;
    let sizes = call(&host, services::WORKSPACE, "file_sizes", json!({"session_id": "s"}))?;
    assert_eq!(sizes["files"]["notes.md"], 5);
    let read = call(
        &host,
        services::WORKSPACE,
        "read_file",
        json!({"session_id": "s", "path": "notes.md"}),
    )?;
    assert_eq!(read["content"], "hello");
    call(
        &host,
        services::WORKSPACE,
        "delete_file",
        json!({"session_id": "s", "path": "notes.md"}),
    )?;
    let sizes = call(&host, services::WORKSPACE, "file_sizes", json!({"session_id": "s"}))?;
    assert_eq!(sizes["files"], json!({}));
    Ok(())
}
