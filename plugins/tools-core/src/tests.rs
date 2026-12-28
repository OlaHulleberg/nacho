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
use nacho_contracts::tools::{InvokeToolReq, InvokeToolRes, RegisterToolReq};
use nacho_contracts::workspace::{ReadFileReq, ReadFileRes, SnapshotRes, WriteFileReq};
use serde_json::{Value, json};

use crate::api;
use crate::builtin::slice_lines;
use crate::host::{Host, HostError, HostFuture, decode, encode};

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
fn attachments_reject_missing_large_and_escaping_files_without_recording() {
    let host = FakeHost::without_project();
    host.files.lock().unwrap().insert("big".into(), "x".repeat(4 * 1024 * 1024 + 1));
    for path in ["big", "missing", "../outside", "/absolute", "a/../b", ".env", "dir/.git/config", "C:\\bad"] {
        assert!(!invoke(&host, "attach_file", json!({"path":path})).ok);
    }
    assert!(host.outputs.lock().unwrap().is_empty());
}

#[test]
fn attachment_event_identifies_the_invoking_call() {
    let host = FakeHost::without_project();
    let request = json!({
        "session_id": "s1", "tool_name": "attach_file",
        "arguments": {"path": "docs/readme.md"},
        "invocation": {"call_id": "attach-1"}
    });
    let result = call(&host, "invoke", request).unwrap();
    assert_eq!(result["ok"], true);
    let events = host.outputs.lock().unwrap();
    assert_eq!(events[0]["kind"], "assistant_attachment");
    assert_eq!(events[0]["payload"]["call_id"], "attach-1");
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
fn external_tool_with_malformed_images_fails_without_leaking_data() {
    let host = FakeHost::new();
    register(&host, "plugin.custom", "bad_images", "service.custom");
    let response = invoke(&host, "bad_images", json!({}));
    assert!(!response.ok);
    assert!(response.images.is_empty());
    assert!(!response.output.contains("iVBOR"));
    assert!(response.output.contains("mime type"));
}

mod retention {
}

#[test]
fn cloud_mutations_do_not_drop_cas() {
    let host = FakeHost::without_project();
    for tool in ["write_file", "edit_file"] {
        for condition in [
            json!({"expected_absent":true}),
            json!({"expected_sha256":"stale"}),
        ] {
            let mut args = json!({"path":"file","content":"data","old_text":"a","new_text":"b"});
            args.as_object_mut()
                .unwrap()
                .extend(condition.as_object().unwrap().clone());
            let response = invoke(&host, tool, args);
            assert!(!response.ok, "{tool}");
        }
    }
}
