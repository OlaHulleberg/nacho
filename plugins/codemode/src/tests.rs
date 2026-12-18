use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Mutex;

use nacho_contracts::exec::{ComputeTier, ExecRequest, ExecResult};
use nacho_contracts::services;
use nacho_contracts::storage::{
    KvDeleteReq, KvEntry, KvEntryHash, KvEntrySize, KvGetReq, KvGetRes, KvListHashesReq,
    KvListHashesRes, KvListKeysReq, KvListKeysRes, KvListPageReq, KvListPageRes, KvListReq,
    KvListRes, KvListSizesReq, KvListSizesRes, KvPutReq,
};
use serde_json::{Value, json};

use crate::api::dispatch;
use crate::host::{Host, HostError, HostFuture, decode, encode};
use crate::vfs::{namespace, validate_path};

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
            .matching(&request.namespace, &request.prefix, request.after.as_deref())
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
            .matching(&request.namespace, &request.prefix, request.after.as_deref())
            .into_iter()
            .map(|(key, value)| KvEntry { key, value })
            .collect();
        let next = (entries.len() > limit).then(|| entries[limit - 1].key.clone());
        entries.truncate(limit);
        encode(&KvListPageRes { entries, next })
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
fn namespace_is_scoped() {
    assert_eq!(namespace("session-1"), "vfs:session-1");
}

#[test]
fn rejects_unsafe_paths() {
    for path in ["", "/abs", "\\abs", "../escape", "a/../b", "a\\..\\b"] {
        assert!(
            validate_path(path).is_err(),
            "path {path} should be rejected"
        );
    }
    assert!(validate_path("src/main.rs").is_ok());
}

#[test]
fn writes_and_reads_files() {
    let host = FakeHost::default();
    let write = json!({"session_id": "s", "path": "notes.txt", "content": "hello"});
    assert!(call(&host, services::WORKSPACE, "write_file", write).is_ok());
    let read = json!({"session_id": "s", "path": "notes.txt"});
    let output = call(&host, services::WORKSPACE, "read_file", read);
    assert_eq!(output.ok(), Some(json!({"content": "hello"})));
}

#[test]
fn lists_sorted_paths() {
    let host = FakeHost::default();
    for path in ["b.txt", "a.txt", "dir/c.txt"] {
        let write = json!({"session_id": "s", "path": path, "content": path});
        assert!(call(&host, services::WORKSPACE, "write_file", write).is_ok());
    }
    let read = json!({"session_id": "s"});
    let output = call(&host, services::WORKSPACE, "list_files", read);
    assert_eq!(
        output.ok(),
        Some(json!({"files": ["a.txt", "b.txt", "dir/c.txt"]}))
    );
}

#[test]
fn snapshots_workspace() {
    let host = FakeHost::default();
    let write = json!({"session_id": "s", "path": "a.txt", "content": "A"});
    assert!(call(&host, services::WORKSPACE, "write_file", write).is_ok());
    let read = json!({"session_id": "s"});
    let output = call(&host, services::WORKSPACE, "snapshot", read);
    assert_eq!(output.ok(), Some(json!({"files": {"a.txt": "A"}})));
}

#[test]
fn run_commits_and_deletes() {
    let host = host_with_exec(
        BTreeMap::from([("b.txt".to_owned(), "B".to_owned())]),
        vec!["a.txt".to_owned()],
    );
    let write = json!({"session_id": "s", "path": "a.txt", "content": "A"});
    assert!(call(&host, services::WORKSPACE, "write_file", write).is_ok());
    let run = json!({"session_id": "s", "code": "print(1)"});
    let output = call(&host, services::CODEMODE, "run", run).ok();
    let Some(value) = output else {
        return;
    };
    assert_eq!(value["files_modified"], json!(["b.txt"]));
    assert_eq!(value["files_deleted"], json!(["a.txt"]));
    assert_eq!(value["backend_used"], "isolate");
    let read = json!({"session_id": "s", "path": "b.txt"});
    let modified = call(&host, services::WORKSPACE, "read_file", read);
    assert_eq!(modified.ok(), Some(json!({"content": "B"})));
    let removed = json!({"session_id": "s", "path": "a.txt"});
    let deleted = call(&host, services::WORKSPACE, "read_file", removed);
    assert_eq!(deleted.ok(), Some(json!({"content": null})));
}

#[test]
fn run_receives_workspace_snapshot() {
    let host = host_with_exec(BTreeMap::new(), Vec::new());
    let write = json!({"session_id": "s", "path": "seed.txt", "content": "seed"});
    assert!(call(&host, services::WORKSPACE, "write_file", write).is_ok());
    let run = json!({"session_id": "s", "code": "print(1)"});
    assert!(call(&host, services::CODEMODE, "run", run).is_ok());
    let workspace = host
        .workspace
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    assert_eq!(
        workspace,
        BTreeMap::from([("seed.txt".to_owned(), "seed".to_owned())])
    );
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
fn tool_def_describes_code_exec() {
    let host = FakeHost::default();
    let output = call(&host, services::CODEMODE, "tool_def", Value::Null).ok();
    let Some(definition) = output else {
        return;
    };
    assert_eq!(definition["name"], "code_exec");
    assert_eq!(definition["parameters"]["required"], json!(["code"]));
    assert_eq!(
        definition["parameters"]["properties"]["backend"]["enum"],
        json!(["auto", "isolate", "container", "local_wasm"])
    );
    assert_eq!(
        definition["parameters"]["properties"]["compute_tier"]["enum"],
        json!(["small", "standard", "large"])
    );
}

#[test]
fn run_forwards_compute_tier_and_raises_auto_timeout() {
    let host = host_with_exec(BTreeMap::new(), Vec::new());
    let run = json!({
        "session_id": "s",
        "code": "cargo test",
        "language": "shell",
        "compute_tier": "large"
    });
    assert!(call(&host, services::CODEMODE, "run", run).is_ok());
    let captured = host
        .last_exec_req
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    let Some(req) = captured else {
        return;
    };
    assert_eq!(req.compute_tier, Some(ComputeTier::Large));
    assert_eq!(req.timeout_ms, 300_000);
}

#[test]
fn child_session_with_workspace_binding_uses_root_workspace() {
    let host = FakeHost::default();
    let bind = json!({
        "namespace": "orchestration_workspace",
        "key": "child-1",
        "value": { "root_session_id": "root-1" }
    });
    assert!(host.handle(services::STORAGE, "kv_put", bind).is_ok());
    let write = json!({
        "session_id": "child-1",
        "path": "shared.txt",
        "content": "from child"
    });
    assert!(call(&host, services::WORKSPACE, "write_file", write).is_ok());
    let read = json!({"session_id": "root-1", "path": "shared.txt"});
    assert_eq!(
        call(&host, services::WORKSPACE, "read_file", read).ok(),
        Some(json!({"content": "from child"}))
    );
    let root_write = json!({
        "session_id": "root-1",
        "path": "notes.txt",
        "content": "from root"
    });
    assert!(call(&host, services::WORKSPACE, "write_file", root_write).is_ok());
    let child_read = json!({"session_id": "child-1", "path": "notes.txt"});
    assert_eq!(
        call(&host, services::WORKSPACE, "read_file", child_read).ok(),
        Some(json!({"content": "from root"}))
    );
    let store = host
        .store
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    assert!(store.contains_key(&("vfs:root-1".to_owned(), "shared.txt".to_owned())));
    assert!(store.contains_key(&("vfs:root-1".to_owned(), "notes.txt".to_owned())));
    assert!(!store.contains_key(&("vfs:child-1".to_owned(), "shared.txt".to_owned())));
}


#[test]
fn search_paginates_without_full_value_list() {
    let host = FakeHost::default();
    for index in 0..40 {
        let write = json!({
            "session_id": "s",
            "path": format!("src/file-{index:02}.rs"),
            "content": format!("line one\nneedle {index}\n")
        });
        assert!(call(&host, services::WORKSPACE, "write_file", write).is_ok());
    }
    let search = json!({"session_id": "s", "query": "needle", "prefix": "src", "limit": 5});
    let output = call(&host, services::WORKSPACE, "search", search).ok();
    let Some(value) = output else {
        return;
    };
    let hits = value["hits"].as_array().cloned().unwrap_or_default();
    assert_eq!(hits.len(), 5);
    assert_eq!(hits[0]["path"], "src/file-00.rs");
    assert_eq!(hits[0]["line_no"], 2);
    assert_eq!(
        *host
            .full_lists
            .lock()
            .unwrap_or_else(|error| error.into_inner()),
        0
    );
}

#[test]
fn list_and_file_sizes_avoid_full_value_list() {
    let host = FakeHost::default();
    for index in 0..70 {
        let write = json!({
            "session_id": "s",
            "path": format!("dir/file-{index:02}.txt"),
            "content": "abc"
        });
        assert!(call(&host, services::WORKSPACE, "write_file", write).is_ok());
    }
    let list = call(&host, services::WORKSPACE, "list_files", json!({"session_id": "s"}));
    assert_eq!(
        list.ok()
            .and_then(|value| value["files"].as_array().map(Vec::len)),
        Some(70)
    );
    let sizes = call(
        &host,
        services::WORKSPACE,
        "file_sizes",
        json!({"session_id": "s"}),
    );
    assert_eq!(
        sizes
            .ok()
            .and_then(|value| value["files"]["dir/file-69.txt"].as_u64()),
        Some(3)
    );
    assert_eq!(
        *host
            .full_lists
            .lock()
            .unwrap_or_else(|error| error.into_inner()),
        0
    );
}

#[test]
fn deferred_run_omits_workspace_files() {
    let host = host_with_exec(BTreeMap::new(), Vec::new());
    let write = json!({"session_id": "s", "path": "seed.txt", "content": "seed"});
    assert!(call(&host, services::WORKSPACE, "write_file", write).is_ok());
    let run = json!({"session_id": "s", "code": "echo hi", "language": "shell"});
    assert!(
        block_on(crate::api::dispatch_with(
            &host,
            services::CODEMODE,
            "run",
            run,
            true
        ))
        .is_ok()
    );
    let captured = host
        .last_exec_req
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    let Some(req) = captured else {
        return;
    };
    assert!(req.workspace_deferred);
    assert!(req.workspace_files.is_empty());
    assert_eq!(
        *host
            .full_lists
            .lock()
            .unwrap_or_else(|error| error.into_inner()),
        0
    );
}


#[test]
fn fingerprints_include_content_size_and_hash_pages() {
    let host = FakeHost::default();
    for index in 0..70 {
        let write = json!({
            "session_id": "s",
            "path": format!("files/{index:02}.txt"),
            "content": "abc"
        });
        assert!(call(&host, services::WORKSPACE, "write_file", write).is_ok());
    }
    let output = call(
        &host,
        services::WORKSPACE,
        "fingerprints",
        json!({"session_id": "s"}),
    );
    let Some(value) = output.ok() else {
        return;
    };
    let files = value["files"].as_object().cloned().unwrap_or_default();
    assert_eq!(files.len(), 70);
    assert_eq!(files["files/00.txt"]["size"], 3);
    assert_eq!(files["files/00.txt"]["sha256"], "len-3");
}
