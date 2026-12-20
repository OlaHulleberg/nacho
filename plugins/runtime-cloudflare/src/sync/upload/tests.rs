use super::*;

use std::collections::{BTreeMap, BTreeSet};

use nacho_contracts::services;
use serde_json::json;

use crate::host::{Host, HostError};

#[test]
fn skips_binary_extensions_and_decode_failures_only() {
    for path in [
        "image.WeBP",
        "icon.AVIF",
        "font.WoFf2",
        "app.AppImage",
        "lib.a",
        "pic.svgz",
    ] {
        assert!(!is_syncable_path(path));
    }
    for path in ["image.webp.txt", "file", "src/main.rs", "icon.svg"] {
        assert!(is_syncable_path(path));
    }
    for message in [
        "stream did not contain valid UTF-8",
        "invalid utf-8 sequence",
    ] {
        assert!(invalid_utf8(&HostError::new("read", message)));
    }
    assert!(!invalid_utf8(&HostError::new("read", "permission denied")));
}

#[test]
fn lockfile_and_maximum_file_fit_nonempty_encoded_batches() {
    let lock = "a".repeat(300 * 1024);
    let max = "b".repeat(MAX_SINGLE_FILE_BYTES);
    let files = Files::from([
        ("Cargo.lock".into(), lock),
        ("large".into(), max),
        ("quoted".into(), "\"".repeat(200 * 1024)),
    ]);
    for (path, text) in &files {
        assert!(
            uploadable_text(Ok(text.clone()), path, "ws")
                .unwrap()
                .is_some()
        );
    }
    let batches = batches(files.clone().into_iter(), &"a".repeat(64)).unwrap();
    assert_eq!(batches.len(), 2);
    for batch in &batches {
        assert!(!batch.files.is_empty());
        assert!(json_bytes(batch).unwrap() <= BATCH_MAX_BYTES);
    }
    let uploaded: Files = batches.into_iter().flat_map(|batch| batch.files).collect();
    assert_eq!(uploaded, files);
}

#[test]
fn skips_raw_or_escaped_oversize_and_retains_only_known_stamps() {
    for result in [
        Ok("x".repeat(MAX_SINGLE_FILE_BYTES + 1)),
        Ok("\0".repeat(400 * 1024)),
        Err(HostError::new("file_too_large", "too large")),
    ] {
        assert_eq!(uploadable_text(result, "known", "ws").unwrap(), None);
    }
    assert!(
        uploadable_text(
            Err(HostError::new("fs_io", "permission denied")),
            "known",
            "ws"
        )
        .is_err()
    );
    let old = Receipt {
        files: BTreeMap::from([("known".into(), Stamp::new("before"))]),
        ..Receipt::default()
    };
    let skipped = BTreeSet::from(["known".into(), "new".into()]);
    assert_eq!(
        snapshot_stamps(&Files::new(), skipped, Some(&old)),
        old.files
    );
}

#[test]
fn receipt_budget_includes_escaped_paths_and_deletions() {
    let stamp = Stamp::new(&"a".repeat(MAX_SINGLE_FILE_BYTES));
    let mut receipt = Receipt {
        revision: "r".repeat(64),
        parent: "p".repeat(64),
        project: "project".into(),
        files: (0..MAX_TOTAL_FILES)
            .map(|i| (format!("{i:050}"), stamp.clone()))
            .collect(),
        ..Receipt::default()
    };
    validate_receipt(&receipt, "ws").unwrap();
    let pending = Ack {
        revision: receipt.revision.clone(),
        staged: receipt.files.clone(),
    };
    assert!(json_bytes(&pending).unwrap() < json_bytes(&receipt).unwrap());
    receipt.deleted_files = (0..MAX_TOTAL_FILES)
        .map(|i| format!("{}-{i}", "\"".repeat(40)))
        .collect();
    assert!(validate_receipt(&receipt, "ws").is_err());
}

struct MockState {
    receipt: Option<Receipt>,
    vfs: BTreeMap<String, String>,
    staged: BTreeMap<String, Stamp>,
    staged_content: BTreeMap<String, String>,
    store: BTreeMap<(String, String), Value>,
    files: BTreeMap<String, String>,
    writes: Vec<(String, String)>,
    changes: Value,
    commits: usize,
}

#[derive(Clone)]
struct MockHost {
    state: std::sync::Arc<std::sync::Mutex<MockState>>,
}

impl MockHost {
    fn http(&self, input: Value) -> Result<Value, HostError> {
        let request: nacho_contracts::http::HttpRequest =
            serde_json::from_value(input).map_err(|e| HostError::new("decode", e.to_string()))?;
        let path = request.url.split("workers.dev").nth(1).unwrap_or(&request.url).to_owned();
        if request.method == "POST" && path.ends_with("/workspace/commit") {
            let (status, body) = self.commit(request.body.as_deref().unwrap_or("null"));
            return Ok(json!({"status": status, "headers": {}, "body": body}));
        }
        let mut state = self.state.lock().unwrap();
        let (status, body) = if request.method == "GET" && path.ends_with("/workspace/manifest") {
            let pending = state
                .staged
                .iter()
                .map(|(p, stamp)| (p.clone(), stamp.clone()))
                .collect::<BTreeMap<_, _>>();
            let pending = (!pending.is_empty()).then(|| json!({"revision": "", "staged": pending}));
            (200, json!({"committed": state.receipt, "pending": pending}).to_string())
        } else if request.method == "GET" && path.ends_with("/changes") {
            (200, state.changes.to_string())
        } else if request.method == "POST" && path.ends_with("/workspace/batch") {
            let batch: Batch = serde_json::from_str(request.body.as_deref().unwrap_or("null"))
                .map_err(|e| HostError::new("decode", e.to_string()))?;
            for (path, content) in &batch.files {
                state.staged.insert(path.clone(), Stamp::new(content));
                state.staged_content.insert(path.clone(), content.clone());
            }
            (200, serde_json::to_string(&batch.ack()).unwrap())
        } else {
            return Err(HostError::new("http", format!("unexpected {path}")));
        };
        Ok(json!({"status": status, "headers": {}, "body": body}))
    }

    fn commit(&self, body: &str) -> (u16, String) {
        let mut state = self.state.lock().unwrap();
        state.commits += 1;
        let commit: Commit = match serde_json::from_str(body) {
            Ok(commit) => commit,
            Err(error) => return (400, error.to_string()),
        };
        let old = state.receipt.clone().unwrap_or_default();
        if commit.manifest.parent != old.revision
            || commit.revision("s").ok().as_deref() != Some(commit.manifest.revision.as_str())
        {
            return (409, json!({"error": "Stale workspace revision"}).to_string());
        }
        let deleted: BTreeSet<String> = old
            .files
            .keys()
            .filter(|path| !commit.manifest.files.contains_key(*path))
            .cloned()
            .collect();
        if deleted != commit.manifest.deleted_files {
            return (409, json!({"error": "Inconsistent deletion set"}).to_string());
        }
        let mut writes = BTreeMap::new();
        for path in commit.manifest.files.keys().chain(&commit.manifest.deleted_files) {
            let before = old.files.get(path);
            let after = commit.manifest.files.get(path);
            if before == after {
                continue;
            }
            let live = state.vfs.get(path).map(|text| Stamp::new(text));
            if live.as_ref() != before && live.as_ref() != after {
                return (
                    409,
                    json!({"error": format!("plugin error [workspace_conflict]: Concurrent workspace edit: {path}")}).to_string(),
                );
            }
            if let Some(expected) = after {
                if state.staged.get(path) != Some(expected) {
                    return (409, json!({"error": "Unacknowledged upload"}).to_string());
                }
                let content = state.staged_content.get(path).cloned().unwrap_or_default();
                if Stamp::new(&content) != *expected {
                    return (409, json!({"error": "Invalid upload"}).to_string());
                }
                writes.insert(path.clone(), content);
            }
        }
        for (path, content) in writes {
            state.vfs.insert(path, content);
        }
        for path in &commit.manifest.deleted_files {
            state.vfs.remove(path);
        }
        state.receipt = Some(commit.manifest.clone());
        state.staged.clear();
        state.staged_content.clear();
        (200, json!({"committed": commit.manifest}).to_string())
    }
}

impl Host for MockHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> crate::host::HostFuture<'a, Result<Value, HostError>> {
        Box::pin(async move {
            let state = self.state.lock().unwrap();
            match (service, method) {
                (services::PROJECTS, "get_bound_session_project") => Ok(json!({
                    "session_id": input["session_id"],
                    "project": {"id":"proj","name":"Repo","root_path":"/repo"}
                })),
                (services::SHELL_LOCAL, "run") => {
                    let request: nacho_contracts::projects::ShellRunWithLimitsReq =
                        serde_json::from_value(input).map_err(|e| HostError::new("decode", e.to_string()))?;
                    if request.run.command.contains("git rev-parse HEAD 2>/dev/null; printf") {
                        Ok(json!({"exit_code":1,"stdout":"","stderr":"","timed_out":false}))
                    } else if request.run.command.contains("git ls-files") {
                        Ok(json!({"exit_code":0,"stdout":"a.txt\0\0","stderr":"","timed_out":false}))
                    } else {
                        Err(HostError::new("shell", "unexpected shell command"))
                    }
                }
                (services::FS_LOCAL, "read") => {
                    let request: nacho_contracts::projects::LocalFsReadReq =
                        serde_json::from_value(input).map_err(|e| HostError::new("decode", e.to_string()))?;
                    let content = state.files.get(&request.path).cloned().unwrap_or_default();
                    Ok(json!({"content": content, "total_lines": 1}))
                }
                (services::FS_LOCAL, "write") => {
                    drop(state);
                    let request: nacho_contracts::projects::LocalFsWriteReq =
                        serde_json::from_value(input).map_err(|e| HostError::new("decode", e.to_string()))?;
                    let path = request.path.clone();
                    self.state.lock().unwrap().writes.push((request.path, request.content));
                    Ok(json!({"ok": true, "path": path}))
                }
                (services::HTTP, "request") => {
                    drop(state);
                    self.http(input)
                }
                (services::STORAGE, "kv_get") => {
                    let ns = input["namespace"].as_str().unwrap_or_default();
                    let key = input["key"].as_str().unwrap_or_default();
                    let value = state
                        .store
                        .get(&(ns.to_owned(), key.to_owned()))
                        .cloned()
                        .unwrap_or(Value::Null);
                    Ok(json!({"value": value}))
                }
                (services::STORAGE, "kv_put") => {
                    drop(state);
                    let ns = input["namespace"].as_str().unwrap_or_default().to_owned();
                    let key = input["key"].as_str().unwrap_or_default().to_owned();
                    self.state
                        .lock()
                        .unwrap()
                        .store
                        .insert((ns, key), input["value"].clone());
                    Ok(Value::Null)
                }
                other => Err(HostError::new("unknown", format!("unexpected {other:?}"))),
            }
        })
    }

    fn emit<'a>(&'a self, _topic: &'a str, _data: Value) -> crate::host::HostFuture<'a, Result<(), HostError>> {
        Box::pin(async { Ok(()) })
    }
}

fn sealed_receipt(mut receipt: Receipt, session: &str) -> Receipt {
    let commit = Commit {
        manifest: receipt.clone(),
        hydration: None,
        origin: None,
    };
    receipt.revision = commit.revision(session).unwrap();
    receipt
}

fn block_on<F: std::future::Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    loop {
        if let std::task::Poll::Ready(value) = future.as_mut().poll(&mut context) {
            return value;
        }
    }
}

fn conflict_config() -> CloudflareConfig {
    CloudflareConfig {
        account: "acct".into(),
        account_id: None,
        r2: None,
        worker_url: "https://worker.workers.dev".into(),
        device_id: Some("dev".into()),
        deployment_id: None,
        api_token: Some("ndev_test".into()),
        worker_api: 6,
        observed: None,
        available: None,
        channel: crate::release::default_channel(),
    }
}

fn conflict_host(config: &CloudflareConfig, old: &Receipt) -> MockHost {
    let store_key = key(config, "s");
    MockHost {
        state: std::sync::Arc::new(std::sync::Mutex::new(MockState {
            receipt: Some(old.clone()),
            vfs: BTreeMap::from([("a.txt".into(), "remote".into())]),
            staged: BTreeMap::new(),
            staged_content: BTreeMap::new(),
            store: BTreeMap::from([(
                ("runtime_cf".into(), store_key),
                serde_json::to_value(old).unwrap(),
            )]),
            files: BTreeMap::from([("a.txt".into(), "local".into())]),
            writes: Vec::new(),
            changes: json!({
                "revision": old.revision,
                "conflicts": [],
                "files": {"a.txt": "remote"},
                "deleted_files": [],
            }),
            commits: 0,
        })),
    }
}

#[test]
fn concurrent_remote_edit_is_backed_up_and_rebased_to_local() {
    let session = "s";
    let old = sealed_receipt(
        Receipt {
            parent: "root".into(),
            project: "proj".into(),
            files: BTreeMap::from([("a.txt".into(), Stamp::new("base"))]),
            ..Receipt::default()
        },
        session,
    );
    let config = conflict_config();
    let host = conflict_host(&config, &old);
    block_on(sync_project_workspace(&host, &config, session)).unwrap();
    let state = host.state.lock().unwrap();
    assert_eq!(state.vfs.get("a.txt").map(String::as_str), Some("local"));
    assert_eq!(state.commits, 3);
    let stored = state
        .store
        .get(&("runtime_cf".into(), key(&config, session)))
        .unwrap();
    let stored: Receipt = serde_json::from_value(stored.clone()).unwrap();
    assert_eq!(stored.files.get("a.txt"), Some(&Stamp::new("local")));
    assert!(stored.parent != old.revision);
    let conflict = state
        .writes
        .iter()
        .find(|(path, _)| path.contains(".git/nacho-conflicts/") && path.ends_with("/a.txt"))
        .expect("remote version backup");
    assert_eq!(conflict.1, "remote");
    assert!(state.writes.iter().any(|(path, _)| path.ends_with("/conflict.json")));
}
