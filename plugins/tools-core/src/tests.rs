#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Mutex;

use nacho_contracts::llm::ToolDef;
use nacho_contracts::projects::{
    GetSessionProjectReq, LocalFsEditReq, LocalFsReadReq, LocalFsReadRes, LocalFsWriteReq,
    ProjectInfo, SessionProjectRes, ShellRunReq, ShellRunRes,
};
use nacho_contracts::services;
use nacho_contracts::storage::{
    KvDeleteReq, KvEntry, KvGetReq, KvGetRes, KvListReq, KvListRes, KvPutReq,
};
use nacho_contracts::tools::{InvokeToolReq, InvokeToolRes, ListToolsRes, RegisterToolReq};
use nacho_contracts::topics;
use nacho_contracts::workspace::{ReadFileReq, ReadFileRes, SnapshotRes, WriteFileReq};
use nacho_kernel::PluginInstance;
use serde_json::{Value, json};

use crate::api;
use crate::builtin::slice_lines;
use crate::host::{Host, HostError, HostFuture, decode, encode};
use crate::manifest::{ID, PROVIDES, REQUIRES};
use crate::native::ToolsCoreNativePlugin;

struct FakeHost {
    storage: Mutex<BTreeMap<(String, String), Value>>,
    files: Mutex<BTreeMap<String, String>>,
    emitted: Mutex<Vec<String>>,
    last_codemode: Mutex<Option<Value>>,
    outputs: Mutex<Vec<Value>>,
    deletes: Mutex<Vec<Value>>,
    fail_delete: Mutex<bool>,
    schedules: Mutex<Vec<Value>>,
    project: Option<ProjectInfo>,
    fs: bool,
    shell: bool,
}

impl FakeHost {
    fn new() -> Self {
        let mut files = BTreeMap::new();
        files.insert("src/lib.rs".to_owned(), "alpha\nbeta".to_owned());
        files.insert("docs/readme.md".to_owned(), "beta docs".to_owned());
        Self {
            storage: Mutex::new(BTreeMap::new()),
            files: Mutex::new(files),
            emitted: Mutex::new(Vec::new()),
            last_codemode: Mutex::new(None),
            outputs: Mutex::new(Vec::new()),
            deletes: Mutex::new(Vec::new()),
            fail_delete: Mutex::new(false),
            schedules: Mutex::new(Vec::new()),
            project: Some(project()),
            fs: true,
            shell: true,
        }
    }

    fn without_project() -> Self {
        let mut host = Self::new();
        host.project = None;
        host
    }

    fn without_fs() -> Self {
        let mut host = Self::new();
        host.fs = false;
        host
    }

    fn without_shell() -> Self {
        let mut host = Self::new();
        host.shell = false;
        host
    }

    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match (service, method) {
            (services::STORAGE, _) => self.storage_call(method, input),
            (services::TIMER, "schedule") => {
                self.schedules.lock().unwrap().push(input);
                Ok(Value::Null)
            }
            (services::EXEC, "discard_output") => {
                if *self.fail_delete.lock().unwrap() {
                    return Err(HostError::new("network", "offline"));
                }
                self.deletes.lock().unwrap().push(input);
                Ok(Value::Null)
            }
            (services::PROJECTS, "get_session_project") => self.session_project(input),
            (services::SESSION, "append_event") => {
                self.outputs.lock().unwrap().push(input);
                Ok(Value::Null)
            }
            (services::EXEC, "snapshot_output") if input["path"] == "dist/large.bin" => {
                assert_eq!(input["container"], true);
                Ok(json!({"key":"private-key","etag":"content-tag","size_bytes":524288000}))
            }
            (services::EXEC, "open_output") => {
                assert_eq!(input["object"]["key"], "private-key");
                Ok(json!("https://example.test/ticket"))
            }
            (services::EXEC, "read_container_file") => {
                assert_eq!(input["session_id"], "s1");
                match input["path"].as_str() {
                    Some("plot.png") => Ok(json!({"size_bytes":2,"bytes_base64":"/wA="})),
                    Some("dist/shot.PNG") => Ok(json!({
                        "size_bytes":68,
                        "bytes_base64":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8Xw8AAwMCAO+ip1sAAAAASUVORK5CYII="
                    })),
                    _ => panic!("unexpected binary read: {input}"),
                }
            }
            (services::FS_LOCAL, "read_bytes") => {
                self.fs_ready()?;
                Err(HostError::new("fs", "local read denied"))
            }
            (services::FS_LOCAL, "read") => self.fs_read(input),
            (services::FS_LOCAL, "write") => self.fs_write(input),
            (services::FS_LOCAL, "edit") => self.fs_edit(input),
            (services::SHELL_LOCAL, "run") => self.shell_run(input),
            (services::WORKSPACE, "read_file") => self.vfs_read(input),
            (services::WORKSPACE, "write_file") => self.vfs_write(input),
            (services::WORKSPACE, "snapshot") => self.vfs_snapshot(input),
            (services::CODEMODE, "run") => {
                *self
                    .last_codemode
                    .lock()
                    .unwrap_or_else(|error| error.into_inner()) = Some(input);
                Ok(code_result())
            }
            ("service.custom", "invoke_tool") => Ok(external_tool_result(&input)),
            _ => Err(HostError::new("unknown", "unknown call")),
        }
    }

    fn storage_call(&self, method: &str, input: Value) -> Result<Value, HostError> {
        match method {
            "kv_get" => self.get(input),
            "kv_put" => self.put(input),
            "kv_compare_put" => {
                if self.get(input.clone())?["value"] != input["expected"] {
                    return Ok(json!(false));
                }
                self.put(input)?;
                Ok(json!(true))
            }
            "kv_list_page" => self.list(input),
            "kv_list_keys" => {
                let rows = self.list(input)?;
                let keys: Vec<_> = rows["entries"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|e| &e["key"])
                    .collect();
                Ok(json!({"keys":keys}))
            }
            "kv_delete" => self.delete(input),
            "kv_list" => self.list(input),
            _ => Err(HostError::new("unknown", "unknown storage call")),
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
            .map(|((_, key), value)| KvEntry {
                key: key.clone(),
                value: value.clone(),
            })
            .collect();
        encode(&KvListRes { entries })
    }

    fn session_project(&self, input: Value) -> Result<Value, HostError> {
        let request: GetSessionProjectReq = decode(input)?;
        encode(&SessionProjectRes {
            session_id: request.session_id,
            project: self.project.clone(),
        })
    }

    fn fs_ready(&self) -> Result<(), HostError> {
        if self.fs {
            Ok(())
        } else {
            Err(HostError::new(
                "service_not_found",
                "service 'service.fs_local' not found",
            ))
        }
    }

    fn fs_read(&self, input: Value) -> Result<Value, HostError> {
        self.fs_ready()?;
        let request: LocalFsReadReq = decode(input)?;
        let content = self.content(&request.path)?;
        let total_lines = content.lines().count() as u32;
        encode(&LocalFsReadRes {
            content: slice_lines(&content, request.start_line, request.end_line),
            total_lines,
        })
    }

    fn fs_write(&self, input: Value) -> Result<Value, HostError> {
        self.fs_ready()?;
        let request: LocalFsWriteReq = decode(input)?;
        self.files
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(request.path, request.content);
        Ok(Value::Null)
    }

    fn fs_edit(&self, input: Value) -> Result<Value, HostError> {
        self.fs_ready()?;
        let request: LocalFsEditReq = decode(input)?;
        let content = self.content(&request.path)?;
        let updated = content.replace(&request.old_text, &request.new_text);
        self.files
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(request.path, updated);
        Ok(Value::Null)
    }

    fn shell_run(&self, input: Value) -> Result<Value, HostError> {
        if !self.shell {
            return Err(HostError::new(
                "service_not_found",
                "service 'service.shell_local' not found",
            ));
        }
        let request: ShellRunReq = decode(input)?;
        encode(&ShellRunRes {
            stdout: format!("ran: {}", request.command),
            stderr: String::new(),
            exit_code: 0,
        })
    }

    fn vfs_read(&self, input: Value) -> Result<Value, HostError> {
        let request: ReadFileReq = decode(input)?;
        encode(&ReadFileRes {
            content: self
                .files
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .get(&request.path)
                .cloned(),
        })
    }

    fn vfs_write(&self, input: Value) -> Result<Value, HostError> {
        let request: WriteFileReq = decode(input)?;
        self.files
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(request.path, request.content);
        Ok(Value::Null)
    }

    fn vfs_snapshot(&self, _input: Value) -> Result<Value, HostError> {
        let files = self
            .files
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        encode(&SnapshotRes { files })
    }

    fn content(&self, path: &str) -> Result<String, HostError> {
        self.files
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(path)
            .cloned()
            .ok_or_else(|| HostError::new("file_not_found", format!("missing {path}")))
    }

    fn file(&self, path: &str) -> Option<String> {
        self.files
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(path)
            .cloned()
    }

    fn emitted(&self) -> Vec<String> {
        self.emitted
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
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

fn project() -> ProjectInfo {
    ProjectInfo {
        id: "p1".to_owned(),
        name: "demo".to_owned(),
        root_path: "/proj".to_owned(),
        remote_url: None,
        git_branch: Some("main".to_owned()),
        changed_count: 0,
    }
}

fn code_result() -> Value {
    json!({
        "stdout": "code-ok",
        "stderr": "",
        "exit_code": 0,
        "files_modified": [],
        "files_deleted": [],
        "backend_used": "isolate"
    })
}

fn external_result() -> Value {
    json!({
        "ok": true,
        "summary": "external done",
        "output": "external output",
        "additions": 2,
        "deletions": 1
    })
}

fn external_tool_result(input: &Value) -> Value {
    let name = input
        .get("tool_name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if name == "good_images" {
        return json!({
            "ok": true,
            "summary": "screenshot taken",
            "output": "screenshot taken",
            "images": [{
                "id": "img-1",
                "name": "shot.png",
                "mime_type": "image/png",
                "size_bytes": 0,
                "data_base64": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8Xw8AAwMCAO+ip1sAAAAASUVORK5CYII="
            }]
        });
    }
    if name == "bad_images" {
        return json!({
            "ok": true,
            "summary": "screenshot taken",
            "output": "screenshot taken",
            "images": [{
                "id": "img-1",
                "name": "shot.png",
                "mime_type": "image/jpeg",
                "size_bytes": 0,
                "data_base64": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8Xw8AAwMCAO+ip1sAAAAASUVORK5CYII="
            }]
        });
    }
    if name == "schema_bad_images" {
        return json!({
            "ok": true,
            "summary": "screenshot taken",
            "output": "screenshot taken",
            "images": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8Xw8AAwMCAO+ip1sAAAAASUVORK5CYII="
        });
    }
    external_result()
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

mod disabled;

fn call(host: &FakeHost, method: &str, input: Value) -> Result<Value, HostError> {
    block_on(api::dispatch(host, services::TOOLS, method, input))
}

fn invoke(host: &FakeHost, name: &str, arguments: Value) -> InvokeToolRes {
    let request = InvokeToolReq {
        session_id: "s1".to_owned(),
        tool_name: name.to_owned(),
        arguments,
        invocation: None,
    };
    decode(call(host, "invoke", encode(&request).unwrap()).unwrap()).unwrap()
}

fn list_defs(host: &FakeHost) -> ListToolsRes {
    decode(call(host, "list_defs", Value::Null).unwrap()).unwrap()
}

fn register(host: &FakeHost, plugin_id: &str, name: &str, service: &str) {
    let request = RegisterToolReq {
        plugin_id: plugin_id.to_owned(),
        service: service.to_owned(),
        def: ToolDef {
            name: name.to_owned(),
            description: "external".to_owned(),
            parameters: json!({"type": "object"}),
        },
    };
    call(host, "register_tool", encode(&request).unwrap()).unwrap();
}

#[test]
fn manifest_is_stable() {
    let plugin = ToolsCoreNativePlugin::default();
    let manifest = plugin.describe();
    assert_eq!(manifest.id, ID);
    assert_eq!(manifest.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(manifest.provides, PROVIDES.to_vec());
    assert_eq!(manifest.requires, REQUIRES.to_vec());
}

#[test]
fn list_defs_exposes_builtin_coding_tools() {
    let host = FakeHost::new();
    let response = list_defs(&host);
    let names: Vec<&str> = response
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    for expected in [
        "attach_file",
        "read_file",
        "write_file",
        "edit_file",
        "run_command",
        "code_exec",
    ] {
        assert!(names.contains(&expected), "missing {expected}");
    }
    assert!(!names.contains(&"list_files"));
    assert!(!names.contains(&"search_files"));
}

#[test]
fn attach_snapshots_only_explicit_files_and_validates_retrieval() {
    let host = FakeHost::without_project();
    let args = json!({"path":"docs/readme.md"});
    assert!(invoke(&host, "attach_file", args.clone()).ok);
    let first = host.outputs.lock().unwrap()[0].clone();
    assert_eq!(first["kind"], "assistant_attachment");
    let request = json!({"session_id":"s1", "id":first["payload"]["id"]});
    host.files.lock().unwrap().insert("docs/readme.md".into(), "edited".into());
    assert!(invoke(&host, "attach_file", args).ok);
    assert_ne!(host.outputs.lock().unwrap()[1]["payload"]["id"], request["id"]);
    let snapshot = call(&host, "read_attachment", request.clone()).unwrap();
    assert_eq!(snapshot["bytes_base64"], "YmV0YSBkb2Nz");
    let id = request["id"].as_str().unwrap();
    assert!(call(&host, "read_attachment", json!({"session_id":"s2","id":id})).is_err());
    host.storage.lock().unwrap().insert(("tool_outputs_v1".into(), format!("s1:{id}:0")), json!("AAAAAAAAAAAA"));
    assert!(call(&host, "read_attachment", request).is_err());
}

#[test]
fn attachments_reject_missing_large_and_escaping_files_without_recording() {
    let host = FakeHost::without_project();
    host.files.lock().unwrap().insert("big".into(), "x".repeat(4 * 1024 * 1024 + 1));
    for path in ["big", "missing", "../outside", "/absolute", "a/../b", ".env", "dir/.git/config", "C:\\bad"] {
        assert!(!invoke(&host, "attach_file", json!({"path":path})).ok);
    }
    assert!(host.outputs.lock().unwrap().is_empty());
}

#[test]
fn object_outputs_keep_bytes_keys_and_tickets_out_of_history() {
    let host = FakeHost::without_project();
    let res = invoke(&host, "attach_file", json!({"path":"dist/large.bin","source":"container"}));
    assert!(res.ok && res.output.is_empty());
    let file = host.outputs.lock().unwrap()[0]["payload"].clone();
    assert_eq!(file["size_bytes"], 524288000);
    assert!(!file.to_string().contains("private-key"));
    assert!(!file.to_string().contains("download_url"));
    assert_eq!(host.storage.lock().unwrap().len(), 2);
    assert!(file["expires_at_ms"].is_u64());
    let req = json!({"session_id":"s1", "id":file["id"]});
    let download = call(&host, "read_attachment", req).unwrap();
    assert_eq!(download["download_url"], "https://example.test/ticket");
    assert!(download.get("bytes_base64").is_none());
    assert!(call(&host, "read_attachment", json!({"session_id":"s2","id":file["id"]})).is_err());
}

#[test]
fn container_outputs_store_raw_bytes_without_echoing_them() {
    let host = FakeHost::without_project();
    let res = invoke(&host, "attach_file", json!({"path":"plot.png","source":"container"}));
    assert!(res.ok && res.output.is_empty());
    let file = host.outputs.lock().unwrap()[0]["payload"].clone();
    assert_eq!(file["size_bytes"], 2);
    assert!(!file.to_string().contains("/wA="));
    let req = json!({"session_id":"s1", "id":file["id"]});
    assert_eq!(call(&host, "read_attachment", req).unwrap()["bytes_base64"], "/wA=");
}

#[test]
fn read_file_returns_validated_sandbox_images_separately_from_text() {
    for host in [FakeHost::without_project(), FakeHost::without_fs()] {
        let response = invoke(&host, "read_file", json!({"path": "./dist/shot.PNG"}));
        assert!(response.ok, "{}", response.output);
        assert!(response.output.is_empty());
        assert_eq!(response.file_path.as_deref(), Some("dist/shot.PNG"));
        assert_eq!(response.images.len(), 1);
        let image = &response.images[0];
        assert_eq!(image.name, "shot.PNG");
        assert_eq!(image.mime_type, "image/png");
        assert_eq!(image.size_bytes, 68);
        assert!(image.data_base64.starts_with("iVBOR"));
        assert!(!image.id.is_empty());
        assert!(host.outputs.lock().unwrap().is_empty());
    }
}

#[test]
fn image_reads_reject_unsafe_paths_bad_bytes_and_local_access_errors() {
    let host = FakeHost::without_project();
    for path in ["../shot.png", "/shot.jpg", ".hidden.gif", "plot.png"] {
        let response = invoke(&host, "read_file", json!({"path": path}));
        assert!(!response.ok);
        assert!(response.images.is_empty());
    }
    let response = invoke(&FakeHost::new(), "read_file", json!({"path":"dist/shot.PNG"}));
    assert!(!response.ok);
    assert!(response.output.contains("local read denied"));
}

#[test]
fn read_file_prefers_local_project() {
    let host = FakeHost::new();
    let response = invoke(&host, "read_file", json!({"path": "src/lib.rs"}));
    assert!(response.ok);
    assert_eq!(response.output, "alpha\nbeta");
    assert_eq!(response.file_path.as_deref(), Some("src/lib.rs"));
}

#[test]
fn read_file_supports_line_ranges() {
    let host = FakeHost::new();
    let response = invoke(
        &host,
        "read_file",
        json!({"path": "src/lib.rs", "start_line": 2, "end_line": 2}),
    );
    assert_eq!(response.output, "beta");
}

#[test]
fn read_file_falls_back_to_workspace() {
    let host = FakeHost::without_project();
    let response = invoke(&host, "read_file", json!({"path": "docs/readme.md"}));
    assert!(response.ok);
    assert_eq!(response.output, "beta docs");
}

#[test]
fn read_file_falls_back_when_local_fs_is_absent() {
    let host = FakeHost::without_fs();
    let response = invoke(&host, "read_file", json!({"path": "src/lib.rs"}));
    assert!(response.ok);
    assert_eq!(response.output, "alpha\nbeta");
}

#[test]
fn write_file_updates_local_project() {
    let host = FakeHost::new();
    let response = invoke(
        &host,
        "write_file",
        json!({"path": "src/new.rs", "content": "fn main() {}"}),
    );
    assert!(response.ok);
    assert_eq!(host.file("src/new.rs").as_deref(), Some("fn main() {}"));
}

#[test]
fn edit_file_returns_diff_counts() {
    let host = FakeHost::new();
    let response = invoke(
        &host,
        "edit_file",
        json!({"path": "src/lib.rs", "old_text": "alpha", "new_text": "gamma"}),
    );
    assert!(response.ok);
    assert_eq!(response.additions, 1);
    assert_eq!(response.deletions, 1);
}

#[test]
fn edit_file_edits_workspace_when_project_is_absent() {
    let host = FakeHost::without_project();
    let response = invoke(
        &host,
        "edit_file",
        json!({"path": "docs/readme.md", "old_text": "docs", "new_text": "notes"}),
    );
    assert!(response.ok);
    assert_eq!(host.file("docs/readme.md").as_deref(), Some("beta notes"));
}

#[test]
fn edit_file_reports_missing_snippet() {
    let host = FakeHost::without_project();
    let response = invoke(
        &host,
        "edit_file",
        json!({"path": "docs/readme.md", "old_text": "absent", "new_text": "x"}),
    );
    assert!(!response.ok);
    assert!(response.output.contains("not found"));
}

#[test]
fn run_command_uses_local_shell() {
    let host = FakeHost::new();
    let response = invoke(&host, "run_command", json!({"command": "cargo test"}));
    assert!(response.ok);
    assert_eq!(response.output, "ran: cargo test");
}

#[test]
fn run_command_falls_back_to_codemode() {
    let host = FakeHost::without_shell();
    let response = invoke(
        &host,
        "run_command",
        json!({
            "command": "cargo test",
            "backend": "container",
            "compute_tier": "large",
            "timeout_ms": 240_000
        }),
    );
    assert!(response.ok);
    assert_eq!(response.output, "code-ok");
    assert_eq!(response.backend_used.as_deref(), Some("isolate"));
    let forwarded = host
        .last_codemode
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    assert_eq!(
        forwarded.as_ref().and_then(|v| v.get("compute_tier")),
        Some(&json!("large"))
    );
}

#[test]
fn code_exec_delegates_to_codemode() {
    let host = FakeHost::without_project();
    let response = invoke(&host, "code_exec", json!({"code": "print(1)"}));
    assert!(response.ok);
    assert_eq!(response.output, "code-ok");
}

#[test]
fn invoke_failure_is_returned_as_data() {
    let host = FakeHost::new();
    let response = invoke(&host, "read_file", json!({"path": "missing.rs"}));
    assert!(!response.ok);
    assert!(response.output.contains("missing.rs"));
    let unknown = invoke(&host, "missing_tool", json!({}));
    assert!(!unknown.ok);
    assert!(unknown.output.contains("not registered"));
}

#[test]
fn invalid_arguments_return_failure() {
    let host = FakeHost::new();
    let response = invoke(&host, "read_file", json!({"wrong": true}));
    assert!(!response.ok);
    assert!(response.output.contains("invalid tool arguments"));
}

#[test]
fn external_tools_round_trip() {
    let host = FakeHost::new();
    register(&host, "plugin.custom", "custom_tool", "service.custom");
    assert!(
        list_defs(&host)
            .tools
            .iter()
            .any(|tool| tool.name == "custom_tool")
    );
    let response = invoke(&host, "custom_tool", json!({"value": 1}));
    assert!(response.ok);
    assert_eq!(response.output, "external output");
    assert_eq!(response.additions, 2);
    let unregister = json!({"plugin_id": "plugin.custom"});
    call(&host, "unregister_plugin", unregister).unwrap();
    assert!(
        !list_defs(&host)
            .tools
            .iter()
            .any(|tool| tool.name == "custom_tool")
    );
}

#[test]
fn external_tool_images_are_validated_and_normalized() {
    let host = FakeHost::new();
    register(&host, "plugin.custom", "good_images", "service.custom");
    let response = invoke(&host, "good_images", json!({}));
    assert!(response.ok);
    assert_eq!(response.images.len(), 1);
    assert_eq!(response.images[0].mime_type, "image/png");
    assert_eq!(response.images[0].size_bytes, 68);
}

#[test]
fn external_tool_with_malformed_images_fails_without_leaking_data() {
    let host = FakeHost::new();
    register(&host, "plugin.custom", "bad_images", "service.custom");
    let response = invoke(&host, "bad_images", json!({}));
    assert!(!response.ok);
    assert!(response.images.is_empty());
    assert!(!response.output.contains("iVBOR"));
    assert!(response.output.contains("mime type"));
}

#[test]
fn external_tool_with_schema_malformed_images_fails_without_leaking_data() {
    let host = FakeHost::new();
    register(&host, "plugin.custom", "schema_bad_images", "service.custom");
    let response = invoke(&host, "schema_bad_images", json!({}));
    assert!(!response.ok);
    assert!(response.images.is_empty());
    assert!(!response.output.contains("iVBOR"));
    assert!(response.output.contains("malformed"));
}

#[test]
fn register_emits_ui_updated() {
    let host = FakeHost::new();
    register(&host, "plugin.custom", "custom_tool", "service.custom");
    assert!(
        host.emitted()
            .iter()
            .any(|topic| topic == topics::UI_UPDATED)
    );
}

#[test]
fn unregister_removes_every_tool_for_plugin() {
    let host = FakeHost::new();
    register(&host, "plugin.custom", "custom_one", "service.custom");
    register(&host, "plugin.custom", "custom_two", "service.custom");
    let names = tool_names(&host);
    assert!(names.contains(&"custom_one".to_owned()));
    assert!(names.contains(&"custom_two".to_owned()));
    call(
        &host,
        "unregister_plugin",
        json!({"plugin_id": "plugin.custom"}),
    )
    .unwrap();
    let names = tool_names(&host);
    assert!(!names.contains(&"custom_one".to_owned()));
    assert!(!names.contains(&"custom_two".to_owned()));
}

fn tool_names(host: &FakeHost) -> Vec<String> {
    list_defs(host)
        .tools
        .into_iter()
        .map(|tool| tool.name)
        .collect()
}

#[test]
fn unknown_method_is_rejected() {
    let host = FakeHost::new();
    let error = call(&host, "missing", Value::Null).expect_err("error");
    assert_eq!(error.code, "unknown_method");
}

mod retention {
    use super::*;
    use crate::execute::outputs::retention::run;

    fn attach(host: &FakeHost, remote: bool) -> Value {
        let path = if remote {
            json!({"path":"dist/large.bin","source":"container"})
        } else {
            json!({"path":"docs/readme.md"})
        };
        assert!(invoke(host, "attach_file", path).ok);
        host.outputs.lock().unwrap().last().unwrap()["payload"].clone()
    }

    fn expire(host: &FakeHost, file: &Value) {
        let key = format!("s1:{}", file["id"].as_str().unwrap());
        let mut rows = host.storage.lock().unwrap();
        rows.get_mut(&("tool_outputs_v1".into(), key.clone()))
            .unwrap()["expires_at_ms"] = json!(1);
        rows.retain(|(namespace, _), _| namespace != "tool_output_due");
        rows.insert(
            ("tool_output_due".into(), format!("{:020}:{key}", 1)),
            json!(1),
        );
    }

    #[test]
    fn inline_expiry_is_enforced_before_the_sweep_and_removes_chunks() {
        let host = FakeHost::without_project();
        let file = attach(&host, false);
        assert!(
            host.schedules
                .lock()
                .unwrap()
                .iter()
                .any(|entry| entry["delay_ms"] == 86_400_000)
        );
        expire(&host, &file);
        assert_eq!(
            call(&host, "read_attachment", file).unwrap_err().code,
            "file_expired"
        );
        block_on(run(&host));
        assert!(host.storage.lock().unwrap().is_empty());
    }

    #[test]
    fn failed_object_cleanup_is_retried_without_reopening_the_file() {
        let host = FakeHost::without_project();
        let file = attach(&host, true);
        expire(&host, &file);
        *host.fail_delete.lock().unwrap() = true;
        block_on(run(&host));
        assert_eq!(
            call(&host, "read_attachment", file).unwrap_err().code,
            "file_expired"
        );
        assert_eq!(
            host.schedules.lock().unwrap().last().unwrap()["delay_ms"],
            60_000
        );
        *host.fail_delete.lock().unwrap() = false;
        block_on(run(&host));
        assert_eq!(host.deletes.lock().unwrap()[0]["key"], "private-key");
        assert!(host.storage.lock().unwrap().is_empty());
    }

    #[test]
    fn policy_applies_to_new_snapshots_and_duplicate_holds_are_idempotent() {
        let host = FakeHost::without_project();
        host.put(
            json!({"namespace":"ui_state","key":"studio","value":{"attachment_retention_days":7}}),
        )
        .unwrap();
        let file = attach(&host, true);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        assert!(
            file["expires_at_ms"]
                .as_u64()
                .unwrap()
                .abs_diff(now + 7 * 86_400_000)
                < 10_000
        );
        assert_eq!(attach(&host, true), file);
        let change = |holder: &str, release: bool| {
            let req = json!({"session_id":"s1","root":"s1","holder":holder,"release":release,"ids":[file["id"]]});
            call(&host, "change_attachment_refs", req).unwrap()
        };
        change("fork", false);
        change("fork", false);
        change("s1", true);
        change("s1", true);
        assert!(host.deletes.lock().unwrap().is_empty());
        assert!(call(&host, "read_attachment", file.clone()).is_ok());
        change("fork", true);
        change("fork", true);
        assert_eq!(host.deletes.lock().unwrap().len(), 1);
        assert!(call(&host, "read_attachment", file).is_err());
    }
}
