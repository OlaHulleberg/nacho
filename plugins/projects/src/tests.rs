#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Mutex;

use nacho_contracts::projects::{
    AddProjectReq, GetSessionProjectReq, GitChangedFile, GitStatusRes, ListProjectsRes,
    ListSessionProjectsRes, LocalFsListRes, LocalFsReadRes, ProjectSessionReq, SelectProjectReq,
    SessionProjectRes,
};
use nacho_contracts::providers::{DetectEnvRes, ReadEnvKeyReq, ReadEnvKeyRes};
use nacho_contracts::services;
use nacho_contracts::storage::{KvDeleteReq, KvGetReq, KvGetRes, KvListReq, KvListRes, KvPutReq};
use nacho_contracts::topics;
use nacho_kernel::PluginInstance;
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture, decode, encode};
use crate::manifest::{ID, PROVIDES, REQUIRES};
use crate::native::ProjectsNativePlugin;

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
fn manifest_is_stable() {
    let plugin = ProjectsNativePlugin::default();
    let manifest = plugin.describe();
    assert_eq!(manifest.id, ID);
    assert_eq!(manifest.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(manifest.provides, PROVIDES.to_vec());
    assert_eq!(manifest.requires, REQUIRES.to_vec());
}

#[test]
fn mount_autoregisters_cwd_without_selecting_it() {
    let host = FakeHost::new();
    block_on(api::mount(&host)).unwrap();
    let projects = list(&host);
    assert_eq!(projects.projects.len(), 1);
    let project = &projects.projects[0];
    assert_eq!(project.name, "nacho");
    assert_eq!(project.root_path, "/work/nacho");
    assert_eq!(project.remote_url.as_deref(), Some("https://host/org/Repo"));
    assert_eq!(projects.active_project_id, None);
    assert!(
        host.emitted()
            .iter()
            .any(|topic| topic == topics::UI_UPDATED)
    );
}

#[test]
fn mount_skips_home_and_root_cwd_and_clears_stale_home_active() {
    let mut home_host = FakeHost::new();
    home_host.cwd = Some("/home/tester".to_owned());
    home_host.home = Some("/home/tester".to_owned());
    block_on(api::mount(&home_host)).unwrap();
    let listed = list(&home_host);
    assert!(listed.projects.is_empty());
    assert_eq!(listed.active_project_id, None);

    let mut root_host = FakeHost::new();
    root_host.cwd = Some("/".to_owned());
    block_on(api::mount(&root_host)).unwrap();
    let listed_root = list(&root_host);
    assert!(listed_root.projects.is_empty());
    assert_eq!(listed_root.active_project_id, None);

    let stale_host = FakeHost::new();
    stale_host.storage.lock().unwrap().insert(
        ("projects".to_owned(), "list".to_owned()),
        json!([
            {"id":"p-home","name":"tester","root_path":"/home/tester","remote_url":null},
            {"id":"p-repo","name":"nacho","root_path":"/work/nacho","remote_url":null}
        ]),
    );
    stale_host.storage.lock().unwrap().insert(
        ("projects".to_owned(), "active".to_owned()),
        json!("p-home"),
    );
    block_on(api::mount(&stale_host)).unwrap();
    let migrated = list(&stale_host);
    assert_eq!(migrated.projects.len(), 2);
    assert_eq!(migrated.active_project_id, None);
}

#[test]
fn mount_without_cwd_leaves_registry_empty() {
    let mut host = FakeHost::new();
    host.cwd = None;
    block_on(api::mount(&host)).unwrap();
    let projects = list(&host);
    assert!(projects.projects.is_empty());
}

#[test]
fn add_deduplicates_by_root_path() {
    let host = FakeHost::new();
    let first = add(&host, "/work/nacho", Some("Nacho"));
    let second = add(&host, "/work/nacho/", Some("Other"));
    assert_eq!(first["id"], second["id"]);
    assert_eq!(second["name"], "Nacho");
    assert_eq!(list(&host).projects.len(), 1);
    assert_eq!(
        list(&host).active_project_id,
        Some(first["id"].as_str().unwrap().to_owned())
    );
}

#[test]
fn registering_a_folder_preserves_the_workspace_selection() {
    let host = FakeHost::new();
    let folder = json!({"path":"/work/one"});
    call(&host, "register", folder.clone()).unwrap();
    assert_eq!(list(&host).active_project_id, None);

    let selected = add(&host, "/work/two", None);
    call(&host, "register", folder).unwrap();
    call(&host, "register", json!({"path":"/work/three"})).unwrap();
    let projects = list(&host);
    assert_eq!(projects.projects.len(), 3);
    assert_eq!(projects.active_project_id.as_deref(), selected["id"].as_str());
}

#[test]
fn add_normalizes_relative_segments() {
    let host = FakeHost::new();
    let info = add(&host, "/work/./nacho/../nacho", None);
    assert_eq!(info["root_path"], "/work/nacho");
}

#[test]
fn select_and_remove_project() {
    let host = FakeHost::new();
    let first = add(&host, "/work/one", None);
    add(&host, "/work/two", None);
    let select = SelectProjectReq {
        project_id: first["id"].as_str().unwrap().to_owned(),
    };
    call(&host, "select", encode(&select).unwrap()).unwrap();
    let projects = list(&host);
    assert_eq!(projects.active_project_id, Some(select.project_id.clone()));
    call(&host, "remove", encode(&select).unwrap()).unwrap();
    let projects = list(&host);
    assert_eq!(projects.projects.len(), 1);
    assert_eq!(projects.active_project_id, None);
}

#[test]
fn removing_the_last_workspace_keeps_the_registry_empty_across_mounts() {
    let host = FakeHost::new();
    let project = &list(&host).projects[0];
    let target = json!({"project_id": project.id});
    call(&host, "select", target.clone()).unwrap();
    call(&host, "remove", target).unwrap();
    assert_eq!(list(&host), ListProjectsRes::default());
    block_on(api::mount(&host)).unwrap();
    assert_eq!(list(&host), ListProjectsRes::default());

    let added = add(&host, &project.root_path, None);
    assert_eq!(added["id"], project.id);
    assert_eq!(list(&host).projects.len(), 1);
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
fn bind_session_and_resolve_project() {
    let host = FakeHost::new();
    let info = add(&host, "/work/one", None);
    let project_id = info["id"].as_str().unwrap().to_owned();
    let bind = ProjectSessionReq {
        session_id: "s1".to_owned(),
        project_id: project_id.clone(),
    };
    call(&host, "bind_session", encode(&bind).unwrap()).unwrap();
    let response: SessionProjectRes = decode(
        call(
            &host,
            "get_session_project",
            encode(&GetSessionProjectReq {
                session_id: "s1".to_owned(),
            })
            .unwrap(),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(response.project.unwrap().id, project_id);
    let assignments: ListSessionProjectsRes =
        decode(call(&host, "list_session_projects", Value::Null).unwrap()).unwrap();
    assert_eq!(assignments.assignments.get("s1"), Some(&project_id));
}

#[test]
fn intercept_system_prompt_injects_stable_project_without_git_state() {
    let host = FakeHost::new();
    let info = add(&host, "/work/nacho", Some("Nacho"));
    let project_id = info["id"].as_str().unwrap().to_owned();
    let bind = ProjectSessionReq {
        session_id: "s-prompt".to_owned(),
        project_id,
    };
    call(&host, "bind_session", encode(&bind).unwrap()).unwrap();
    let payload = json!({
        "session_id": "s-prompt",
        "base": "Base prompt.",
        "sections": []
    });
    let updated = block_on(api::intercept_system_prompt(&host, payload)).unwrap();
    let sections = updated["sections"].as_array().unwrap();
    assert_eq!(sections.len(), 1);
    let content = sections[0]["content"].as_str().unwrap();
    assert!(content.contains("Active project: Nacho at /work/nacho."));
    assert!(!content.contains("Git branch"));
}

#[test]
fn get_session_project_falls_back_to_active() {
    let host = FakeHost::new();
    add(&host, "/work/nacho", None);
    let response: SessionProjectRes = decode(
        call(
            &host,
            "get_session_project",
            encode(&GetSessionProjectReq {
                session_id: "unknown".to_owned(),
            })
            .unwrap(),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(response.project.unwrap().root_path, "/work/nacho");
}

#[test]
fn bound_session_project_does_not_fall_back_to_active() {
    let host = FakeHost::new();
    let info = add(&host, "/work/nacho", None);
    let project_id = info["id"].as_str().unwrap().to_owned();
    let active: SessionProjectRes = decode(
        call(
            &host,
            "get_session_project",
            encode(&GetSessionProjectReq {
                session_id: "unbound".to_owned(),
            })
            .unwrap(),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(active.project.unwrap().id, project_id);
    let bound: SessionProjectRes = decode(
        call(
            &host,
            "get_bound_session_project",
            encode(&GetSessionProjectReq {
                session_id: "unbound".to_owned(),
            })
            .unwrap(),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(bound.project.is_none());
    let bind = ProjectSessionReq {
        session_id: "unbound".to_owned(),
        project_id,
    };
    call(&host, "bind_session", encode(&bind).unwrap()).unwrap();
    let bound: SessionProjectRes = decode(
        call(
            &host,
            "get_bound_session_project",
            encode(&GetSessionProjectReq {
                session_id: "unbound".to_owned(),
            })
            .unwrap(),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(bound.project.is_some());
}

#[test]
fn project_info_is_enriched_with_git_status() {
    let host = FakeHost::new();
    let projects = list(&host);
    let project = &projects.projects[0];
    assert_eq!(project.git_branch.as_deref(), Some("main"));
    assert_eq!(project.changed_count, 1);
}

#[test]
fn absent_git_service_is_best_effort() {
    let mut host = FakeHost::new();
    host.git = false;
    let projects = list(&host);
    let project = &projects.projects[0];
    assert_eq!(project.git_branch, None);
    assert_eq!(project.remote_url, None);
    assert_eq!(project.changed_count, 0);
}

#[test]
fn read_and_list_forward_to_local_fs() {
    let host = FakeHost::new();
    add(&host, "/work/nacho", None);
    let response: LocalFsReadRes =
        decode(call(&host, "read_file", json!({"path": "src/lib.rs"})).unwrap()).unwrap();
    assert_eq!(response.content, "contents");
    let listing: LocalFsListRes =
        decode(call(&host, "list_files", json!({"path": "src"})).unwrap()).unwrap();
    assert!(listing.entries.is_empty());
}

#[test]
fn unknown_method_is_rejected() {
    let host = FakeHost::new();
    let error = call(&host, "missing", Value::Null).expect_err("error");
    assert_eq!(error.code, "unknown_method");
}

#[test]
fn select_and_bind_empty_project_allows_no_workspace_threads() {
    let host = FakeHost::new();
    let info = add(&host, "/work/one", None);
    let project_id = info["id"].as_str().unwrap().to_owned();
    assert_eq!(list(&host).active_project_id.as_deref(), Some(project_id.as_str()));

    let bind_none = ProjectSessionReq {
        session_id: "s-none".to_owned(),
        project_id: String::new(),
    };
    call(&host, "bind_session", encode(&bind_none).unwrap()).unwrap();
    let bound: SessionProjectRes = decode(
        call(
            &host,
            "get_session_project",
            encode(&GetSessionProjectReq {
                session_id: "s-none".to_owned(),
            })
            .unwrap(),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(bound.project.is_none());

    let clear_default = SelectProjectReq {
        project_id: String::new(),
    };
    call(&host, "select", encode(&clear_default).unwrap()).unwrap();
    assert_eq!(list(&host).active_project_id, None);
    let unbound: SessionProjectRes = decode(
        call(
            &host,
            "get_session_project",
            encode(&GetSessionProjectReq {
                session_id: "s-fresh".to_owned(),
            })
            .unwrap(),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(unbound.project.is_none());
}

#[test]
fn workspace_suggestions_are_empty_without_a_project_but_explicit_targets_fail() {
    let host = FakeHost::default();
    for input in [json!({}), json!({"session_id": "unbound"})] {
        let files: LocalFsListRes = decode(call(&host, "list_files", input).unwrap()).unwrap();
        assert!(files.entries.is_empty());
    }
    for input in [json!({"project_id": "missing"}), json!({"path": "src"})] {
        assert_eq!(call(&host, "list_files", input).unwrap_err().code, "no_project");
    }
    assert_eq!(call(&host, "read_file", json!({"path":"file"})).unwrap_err().code, "no_project");
}

#[test]
fn origins_normalize_without_credentials_and_preserve_case_sensitive_paths() {
    for url in [
        "git@HOST:org/Repo.git",
        "ssh://git@Host/org/Repo.git/",
        "https://user:secret@host/org/Repo.git?token=secret",
        "https://host/org/Repo///",
    ] {
        assert_eq!(
            crate::remotes::normalize_remote_url(url).as_deref(),
            Some("https://host/org/Repo")
        );
    }
    for url in ["", "/local/dir", "file:///local/repo.git", "https://host/"] {
        assert!(crate::remotes::normalize_remote_url(url).is_none());
    }
}

#[test]
fn checkout_binds_to_portable_id_without_changing_session_assignment() {
    let host = FakeHost::new();
    let project = call(
        &host,
        "add",
        json!({
            "root_path":"", "name":"Synced", "remote_url":"https://token@host/org/Repo.git/"
        }),
    )
    .unwrap();
    assert_eq!(project["remote_url"], "https://host/org/Repo");
    call(
        &host,
        "bind_session",
        json!({"session_id":"s","project_id":project["id"]}),
    )
    .unwrap();
    let checkout = add(&host, "/local/checkout", None);
    assert_eq!(checkout["id"], project["id"]);
    assert_eq!(checkout["name"], "Synced");
    assert_eq!(list(&host).projects.len(), 1);
    let bound = call(&host, "get_session_project", json!({"session_id":"s"})).unwrap();
    assert_eq!(bound["project"]["root_path"], "/local/checkout");
}

#[test]
fn portable_project_skips_local_operations_even_with_another_active_checkout() {
    let host = FakeHost::new();
    let project = call(
        &host,
        "add",
        json!({"path":" ", "remote_url":"git@host:other/repo.git"}),
    )
    .unwrap();
    call(
        &host,
        "bind_session",
        json!({"session_id":"s","project_id":project["id"]}),
    )
    .unwrap();
    add(&host, "/unrelated", None);
    call(
        &host,
        "set_session_root",
        json!({"session_id":"s","root_path":"/stale"}),
    )
    .unwrap();
    let bound = call(&host, "get_session_project", json!({"session_id":"s"})).unwrap();
    assert_eq!(bound["project"]["root_path"], "");
    let target = json!({"session_id":"s","path":"src/main.rs"});
    assert_eq!(
        call(&host, "list_files", target.clone()).unwrap()["entries"],
        json!([])
    );
    assert_eq!(
        call(&host, "read_file", target.clone()).unwrap()["content"],
        ""
    );
    assert_eq!(
        call(&host, "git_status", target.clone()).unwrap()["is_repo"],
        false
    );
    assert_eq!(call(&host, "git_diff", target).unwrap()["lines"], json!([]));
    assert_eq!(list(&host).projects.len(), 2);
}

#[test]
fn prunes_ephemeral_appimage_mounts_and_degrades_missing_workspace_list_files() {
    let mut host = FakeHost::new();
    host.cwd = Some("/tmp/.mount_NachoXYZ/usr".to_owned());
    host.storage.lock().unwrap().insert(
        ("projects".to_owned(), "list".to_owned()),
        json!([
            {"id":"p-stale","name":"usr","root_path":"/tmp/.mount_NachoOLD/usr","remote_url":null},
            {"id":"p-real","name":"real","root_path":"/work/missing","remote_url":null}
        ]),
    );
    host.storage.lock().unwrap().insert(
        ("projects".to_owned(), "active".to_owned()),
        json!("p-stale"),
    );
    block_on(api::mount(&host)).unwrap();
    let listed = list(&host);
    assert_eq!(listed.projects.len(), 1);
    assert_eq!(listed.projects[0].id, "p-real");
    assert_eq!(listed.active_project_id, None);
    let err = call(&host, "add", json!({"path":"/tmp/.mount_NachoNEW/usr"})).unwrap_err();
    assert_eq!(err.code, "invalid_path");

    host.missing_fs = true;
    call(&host, "select", json!({"project_id":"p-real"})).unwrap();
    let files: LocalFsListRes =
        decode(call(&host, "list_files", json!({})).unwrap()).unwrap();
    assert!(files.entries.is_empty());
}
