use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Mutex;

use nacho_contracts::exec::{ExecRequest, ExecResult};
use nacho_contracts::services;
use nacho_contracts::storage::{
    KvDeleteReq, KvEntry, KvEntryHash, KvEntrySize, KvGetReq, KvGetRes, KvListHashesReq,
    KvListHashesRes, KvListKeysReq, KvListKeysRes, KvListPageReq, KvListPageRes, KvListReq,
    KvListRes, KvListSizesReq, KvListSizesRes, KvPutReq,
};
use serde_json::{Value, json};

use crate::api::dispatch;
use crate::host::{Host, HostError, HostFuture, decode, encode};

#[derive(Default)]
struct FakeHost {
    store: Mutex<BTreeMap<(String, String), Value>>,
    exec: Mutex<Option<ExecResult>>,
    workspace: Mutex<BTreeMap<String, String>>,
    last_exec_req: Mutex<Option<ExecRequest>>,
    full_lists: Mutex<usize>,
}

impl FakeHost {
    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match (service, method) {
            (services::STORAGE, "kv_get") => self.get(input),
            (services::STORAGE, "kv_put") => self.put(input),
            (services::STORAGE, "kv_delete") => self.delete(input),
            (services::STORAGE, "kv_list") => self.list(input),
            (services::STORAGE, "kv_list_keys") => self.list_keys(input),
            (services::STORAGE, "kv_list_page") => self.list_page(input),
            (services::STORAGE, "kv_list_sizes") => self.list_sizes(input),
            (services::STORAGE, "kv_list_hashes") => self.list_hashes(input),
            (services::EXEC, "workspace") => self.workspace_request(decode(input)?),
            (services::EXEC, "exec") => self.exec(input),
            _ => Err(HostError::new("unknown", "unknown method")),
        }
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

    fn delete(&self, input: Value) -> Result<Value, HostError> {
        let request: KvDeleteReq = decode(input)?;
        self.store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&(request.namespace, request.key));
        Ok(Value::Null)
    }

    fn list(&self, input: Value) -> Result<Value, HostError> {
        let request: KvListReq = decode(input)?;
        *self
            .full_lists
            .lock()
            .unwrap_or_else(|error| error.into_inner()) += 1;
        let store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let entries = store
            .iter()
            .filter(|((namespace, key), _)| {
                namespace == &request.namespace && key.starts_with(request.prefix.as_str())
            })
            .map(|((_, key), value)| KvEntry {
                key: key.clone(),
                value: value.clone(),
            })
            .collect();
        drop(store);
        encode(&KvListRes { entries })
    }

    fn matching(&self, namespace: &str, prefix: &str, after: Option<&str>) -> Vec<(String, Value)> {
        let store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        store
            .iter()
            .filter(|((ns, key), _)| {
                ns == namespace
                    && key.starts_with(prefix)
                    && after.is_none_or(|cursor| key.as_str() > cursor)
            })
            .map(|((_, key), value)| (key.clone(), value.clone()))
            .collect()
    }

    fn list_keys(&self, input: Value) -> Result<Value, HostError> {
        let request: KvListKeysReq = decode(input)?;
        let limit = request.limit.unwrap_or(1024).clamp(1, 10_000);
        let mut keys: Vec<String> = self
            .matching(
                &request.namespace,
                &request.prefix,
                request.after.as_deref(),
            )
            .into_iter()
            .map(|(key, _)| key)
            .collect();
        let next = (keys.len() > limit).then(|| keys[limit - 1].clone());
        keys.truncate(limit);
        encode(&KvListKeysRes { keys, next })
    }

    fn list_sizes(&self, input: Value) -> Result<Value, HostError> {
        let request: KvListSizesReq = decode(input)?;
        let limit = request.limit.unwrap_or(1024).clamp(1, 10_000);
        let mut rows: Vec<(String, Value)> = self.matching(
            &request.namespace,
            &request.prefix,
            request.after.as_deref(),
        );
        let next = (rows.len() > limit).then(|| rows[limit - 1].0.clone());
        rows.truncate(limit);
        let entries = rows
            .into_iter()
            .filter_map(|(key, value)| {
                value.as_str().map(|content| KvEntrySize {
                    key,
                    size_bytes: content.len(),
                })
            })
            .collect();
        encode(&KvListSizesRes { entries, next })
    }

    fn list_hashes(&self, input: Value) -> Result<Value, HostError> {
        let request: KvListHashesReq = decode(input)?;
        let limit = request.limit.unwrap_or(64).clamp(1, 512);
        let mut rows = self.matching(
            &request.namespace,
            &request.prefix,
            request.after.as_deref(),
        );
        let next = (rows.len() > limit).then(|| rows[limit - 1].0.clone());
        rows.truncate(limit);
        let entries = rows
            .into_iter()
            .map(|(key, value)| {
                let content = value.as_str().unwrap_or_default().to_owned();
                KvEntryHash {
                    key,
                    sha256: format!("len-{}", content.len()),
                    size_bytes: content.len(),
                }
            })
            .collect();
        encode(&KvListHashesRes { entries, next })
    }

    fn list_page(&self, input: Value) -> Result<Value, HostError> {
        let request: KvListPageReq = decode(input)?;
        let limit = request.limit.unwrap_or(32).clamp(1, 512);
        let mut entries: Vec<KvEntry> = self
            .matching(
                &request.namespace,
                &request.prefix,
                request.after.as_deref(),
            )
            .into_iter()
            .map(|(key, value)| KvEntry { key, value })
            .collect();
        let next = (entries.len() > limit).then(|| entries[limit - 1].key.clone());
        entries.truncate(limit);
        encode(&KvListPageRes { entries, next })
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
        *self
            .workspace
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = request.workspace_files.clone();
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
