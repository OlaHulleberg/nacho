#![allow(clippy::unwrap_used, clippy::panic)]

use super::*;
use crate::host::{HostFuture, block_on};
use nacho_boat_client::ownership::digest;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::Mutex;
use tempfile::TempDir;

#[derive(PartialEq, Eq)]
enum Fault {
    BusyStop,
    InterruptPublication,
    FailCommit,
    ConcurrentEdit,
    ChangeSession,
    ChangeFile,
    BumpGenerationOnNextCas,
}

struct Fixture {
    dir: TempDir,
    session: Mutex<Value>,
    files: Mutex<BTreeMap<String, String>>,
    git: Mutex<Vec<String>>,
    events: Mutex<Vec<Value>>,
    fault: Mutex<Option<Fault>>,
    py_envs: Mutex<Vec<(String, BTreeMap<String, String>)>>,
}

impl Fixture {
    fn new() -> Self {
        let now = lease::now_epoch_ms();
        Self {
            dir: tempfile::tempdir().unwrap(),
            session: Mutex::new(json!({
                "sandbox_id": "vm", "verified_at_ms": now, "archive_after_ms": now + 1_000_000
            })),
            files: Mutex::default(),
            git: Mutex::default(),
            events: Mutex::default(),
            fault: Mutex::default(),
            py_envs: Mutex::default(),
        }
    }

    fn trigger(&self, fault: Fault) -> bool {
        let mut next = self.fault.lock().unwrap();
        next.take_if(|f| *f == fault).is_some()
    }

    fn edit(&self, path: &str, text: &str) {
        self.files.lock().unwrap().insert(path.into(), text.into());
    }

    fn run(&self, code: &str) -> Result<Value, HostError> {
        self.run_with_env(code, json!({}))
    }

    fn run_with_env(&self, code: &str, env_vars: Value) -> Result<Value, HostError> {
        let req = decode(json!({
            "exec": {"session_id":"shared","code":code,"workspace_deferred":true},
            "env_vars": env_vars,
            "git_handle": code
        }))?;
        block_on(execute(self, req, decode(json!({}))?, &mut String::new()))
    }

    fn inspect(&self, include_contents: bool) -> Result<Value, HostError> {
        let req: recovery::InspectWorkspaceReq = decode(json!({
            "session_id": "shared",
            "include_contents": include_contents,
        }))?;
        block_on(run_recovery_with_cfg(
            self,
            RecoveryAction::Inspect(req),
            decode(json!({}))?,
            &mut String::new(),
        ))
    }

    fn reconcile_ws(&self, input: Value) -> Result<Value, HostError> {
        let has_expected = input.get("expected_vm_revision").is_some();
        let req: recovery::ReconcileWorkspaceReq = decode(input)?;
        block_on(run_recovery_with_cfg(
            self,
            RecoveryAction::Reconcile { req, has_expected },
            decode(json!({}))?,
            &mut String::new(),
        ))
    }

    fn cas(&self, input: Value) -> Result<Value, HostError> {
        let mut state = self.session.lock().unwrap();
        if self.trigger(Fault::ChangeSession) {
            state["revision"] = json!(digest("newer"));
            state["inputs"] = json!({"fresh": digest("file")});
            state["gh_bridge_revision"] = json!("new-bridge");
        }
        if self.trigger(Fault::BumpGenerationOnNextCas) {
            state["generation"] = json!(1);
            state["sandbox_id"] = json!("vm-next");
            return Ok(json!(false));
        }
        if *state != input["expected"] {
            return Ok(json!(false));
        }
        if state["sync"]["Applying"].is_object() && self.trigger(Fault::InterruptPublication) {
            state["sync"]["Applying"]["since_ms"] = json!(0);
            return Err(HostError::new("storage", "interrupted publication"));
        }
        *state = input["value"].clone();
        Ok(json!(true))
    }

    fn http(&self, input: Value) -> Result<Value, HostError> {
        let body: Value = serde_json::from_str(input["body"].as_str().unwrap()).unwrap();
        let response = if input["method"] == "PUT" {
            fs::write(
                self.dir.path().join(
                    body["path"]
                        .as_str()
                        .unwrap()
                        .strip_prefix("/tmp/")
                        .unwrap(),
                ),
                body["content"].as_str().unwrap(),
            )
            .unwrap();
            json!({"ok":true})
        } else {
            let env: BTreeMap<String, String> = body
                .get("env")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            self.command(body["command"].as_str().unwrap(), &env)?
        };
        Ok(json!({"status":200,"body":response.to_string()}))
    }

    fn command(&self, code: &str, env: &BTreeMap<String, String>) -> Result<Value, HostError> {
        if code.contains("nacho-workspaced") && !self.dir.path().join("owner").exists() {
            return Ok(json!({"exitCode":127}));
        }
        let root = self.dir.path().join("workspace");
        if code.contains("NACHO_PY") {
            let op = code
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(3))
                .unwrap_or("")
                .to_owned();
            self.py_envs.lock().unwrap().push((op, env.clone()));
        }
        if code == "printf A" {
            fs::write(root.join("tracked"), "dirty").unwrap();
            self.edit("b", "second");
            assert_eq!(self.run("printf B")?["result"]["stdout"], "B");
        }
        let dir = self.dir.path().to_str().unwrap();
        let script = code
            .replace("/home/user/.nacho", &format!("{dir}/meta"))
            .replace(WORKSPACE_ROOT, root.to_str().unwrap())
            .replace("/tmp/nacho-", &format!("{dir}/nacho-"))
            .replace("Path(path)", &format!("(Path('{dir}') / Path(path).name)"));
        let mut command = Command::new("sh");
        command.env_clear();
        if self.dir.path().join("owner").exists() {
            command.env("NACHO_WORKSPACED_BIN", self.dir.path().join("owner"));
        }
        command
            .env("PATH", std::env::var_os("PATH").unwrap())
            .envs(env.iter());
        if !code.contains("NACHO_PY") {
            command.current_dir(root);
        }
        let out = command.args(["-c", &script]).output().unwrap();
        Ok(
            json!({"exitCode":out.status.code(), "stdout":String::from_utf8_lossy(&out.stdout),
            "stderr":String::from_utf8_lossy(&out.stderr)}),
        )
    }

    fn workspace(&self, method: &str, input: Value) -> Value {
        if method == "read_files" && self.trigger(Fault::ChangeFile) {
            self.edit("path", "new");
        }
        if method == "commit" {
            return self.commit(input);
        }
        let files = self.files.lock().unwrap();
        let mut result = json!({"files":{}});
        if method == "fingerprints" {
            for (name, value) in files.iter() {
                result["files"][name] = json!({"sha256":digest(value),"size":value.len()});
            }
        } else {
            assert_eq!(method, "read_files");
            for path in input["paths"].as_array().unwrap() {
                let name = path.as_str().unwrap();
                result["files"][name] = json!(files[name]);
            }
        }
        result
    }

    fn commit(&self, input: Value) -> Value {
        let req: nacho_contracts::exec::ExecWorkspaceReq = decode(input).unwrap();
        if self.trigger(Fault::ConcurrentEdit) {
            self.edit("tracked", "concurrent");
        }
        let mut files = self.files.lock().unwrap();
        let mut modified = Vec::new();
        let mut deleted = Vec::new();
        for (path, text) in req.files {
            let current = files.get(&path);
            if current == Some(&text) || current.map(digest) == req.expected_hashes[&path] {
                files.insert(path.clone(), text);
                modified.push(path);
            }
        }
        for path in req.deleted_files {
            let current = files.get(&path);
            if current.is_none() || current.map(digest) == req.expected_hashes[&path] {
                files.remove(&path);
                deleted.push(path);
            }
        }
        json!({"modified":modified,"deleted":deleted})
    }

    fn check_baseline(&self) {
        let state = self.session.lock().unwrap();
        let baseline = fs::read(self.dir.path().join(".nacho-baseline.json")).unwrap();
        let baseline: Value = serde_json::from_slice(&baseline).unwrap();
        assert!(state["sync"].is_null());
        assert_eq!(state["revision"], baseline["revision"]);
        let files = self.files.lock().unwrap();
        assert_eq!(files.len(), state["inputs"].as_object().unwrap().len());
        for (name, text) in files.iter() {
            assert_eq!(baseline["files"][name], *text);
            assert_eq!(state["inputs"][name], digest(text));
        }
    }
}

impl Host for Fixture {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        Box::pin(async move {
            match (service, method) {
                (services::STORAGE, "kv_get") => Ok(json!({"value":*self.session.lock().unwrap()})),
                (services::STORAGE, "kv_compare_put") => self.cas(input),
                (services::STORAGE, "log_read") => Ok(json!({
                    "entries":[{"seq":1,"data":{"expected_epoch":0,"next":{"Bound":"vm"}}}]
                })),
                (services::HTTP, "request") if input["method"] == "GET" => {
                    let cfg = busy_config();
                    let scope = nacho_boat_client::ownership::Scope::new(self, &cfg, Some("shared")).await?;
                    let row = json!({"id":"vm","state":"ready","type":"small","labels":scope.labels(),
                        "archiveAfter":"2099-01-01T00:00:00Z"});
                    Ok(json!({"status":200,"body":row.to_string()}))
                }
                (services::HTTP, "request") if input["url"].as_str().unwrap().ends_with("/stop") => {
                    assert!(self.trigger(Fault::BusyStop));
                    Err(HostError::new("busy", "VM is in use"))
                }
                (services::HTTP, "request") => self.http(input),
                (services::WORKSPACE, "commit") if self.trigger(Fault::FailCommit) => {
                    Err(HostError::new("transient", "commit unavailable"))
                }
                (services::WORKSPACE, _) => Ok(self.workspace(method, input)),
                (services::WORKSPACE_GIT, _) => {
                    self.git.lock().unwrap().push(method.into());
                    Ok(json!({}))
                }
                _ => panic!("unexpected call: {service}.{method}"),
            }
        })
    }

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<(), HostError>> {
        if topic == "workspace.sync" {
            self.events.lock().unwrap().push(data);
        }
        Box::pin(async { Ok(()) })
    }
}

#[test]
fn command_a_finishing_after_b_does_not_roll_back_workspace() {
    let host = Fixture::new();
    host.edit("tracked", "base");
    assert_eq!(host.run("printf A").unwrap()["result"]["stdout"], "A");
    host.check_baseline();
    host.edit("c", "third");
    let result = host.run("cat tracked b c").unwrap();
    assert_eq!(result["result"]["stdout"], "dirtysecondthird");
    host.check_baseline();
}

#[test]
fn failed_publication_recovers_before_planning_a_different_delta() {
    let host = Fixture::new();
    for index in 0..40 {
        host.edit(&format!("chunk-{index}"), "original");
    }
    *host.fault.lock().unwrap() = Some(Fault::InterruptPublication);
    assert_eq!(host.run("false").unwrap_err().code, "storage");
    let root = host.dir.path().join("workspace");
    fs::write(root.join("chunk-1"), "dirty").unwrap();
    host.files.lock().unwrap().remove("chunk-2");
    host.edit("extra", "next");
    let result = host.run("cat chunk-1 extra").unwrap();
    assert_eq!(result["result"]["stdout"], "dirtynext");
    assert!(!root.join("chunk-2").exists());
    host.check_baseline();
}

#[test]
fn workspace_conflict_is_adopted_not_raised() {
    let host = Fixture::new();
    host.edit("log", "base");
    host.run("true").unwrap();
    fs::write(host.dir.path().join("workspace/log"), "vm").unwrap();
    host.git.lock().unwrap().clear();
    host.edit("log", "vfs");
    let result = host.run("cat log").unwrap();
    assert_eq!(result["result"]["exit_code"], 0);
    assert_eq!(result["result"]["stdout"], "vm");
    assert_eq!(host.files.lock().unwrap()["log"], "vm");
    assert_eq!(host.events.lock().unwrap()[0]["adopted"], json!(["log"]));
    host.check_baseline();
    assert_eq!(*host.git.lock().unwrap(), ["begin_git", "finish_git"]);
}

#[test]
fn stale_binding_cannot_update_a_replaced_session() {
    let host = Fixture::new();
    let old: BoatSessionState = decode(host.session.lock().unwrap().clone()).unwrap();
    for field in ["generation", "sandbox_id"] {
        let mut changed = encode(&old).unwrap();
        changed[field] = if field == "generation" {
            json!(1)
        } else {
            json!("new")
        };
        *host.session.lock().unwrap() = changed.clone();
        let err = block_on(session::invalidate(&host, "shared", &old)).unwrap_err();
        assert_eq!(err.code, "boat_ownership");
        assert_eq!(*host.session.lock().unwrap(), changed);
    }
}

#[test]
fn legacy_lost_publication_requires_a_proven_successor_and_keeps_vm_edits() {
    let host = Fixture::new();
    host.edit("base", "initial");
    host.run("true").unwrap();
    let previous = host.session.lock().unwrap().clone();
    host.edit("b", "second");
    host.run("true").unwrap();
    fs::write(host.dir.path().join("workspace/b"), "dirty").unwrap();
    *host.session.lock().unwrap() = previous;
    host.edit("c", "third");
    let result = host.run("cat b c").unwrap();
    assert_eq!(result["result"]["stdout"], "dirtythird");
    host.check_baseline();
}

#[test]
fn unknown_vm_revision_is_reconciled_before_applying_new_files() {
    let host = Fixture::new();
    host.edit("base", "initial");
    host.run("true").unwrap();
    let path = host.dir.path().join(".nacho-baseline.json");
    let mut baseline: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    baseline["revision"] = json!(digest("unknown"));
    fs::write(&path, baseline.to_string()).unwrap();
    host.edit("c", "third");
    assert_eq!(host.run("cat c").unwrap()["result"]["stdout"], "third");
    host.check_baseline();
}

#[test]
fn lease_verification_retries_a_lost_cas_without_publishing_old_inputs() {
    let host = Fixture::new();
    let old: BoatSessionState = decode(host.session.lock().unwrap().clone()).unwrap();
    let grant = LeaseGrant {
        archive_after: None,
        archive_after_ms: Some(lease::now_epoch_ms() + 2_000_000),
        granted_window_ms: 2_000_000,
        effective_deadline_ms: lease::now_epoch_ms() + 2_000_000,
    };
    *host.fault.lock().unwrap() = Some(Fault::ChangeSession);
    block_on(session::verify(&host, "shared", &old, &grant)).unwrap();
    let state = host.session.lock().unwrap();
    assert_eq!(state["archive_after_ms"], json!(grant.archive_after_ms));
    assert_eq!(state["revision"], digest("newer"));
    assert_eq!(state["inputs"]["fresh"], digest("file"));
    assert_eq!(state["gh_bridge_revision"], "new-bridge");
}

#[test]
fn changing_vfs_bytes_during_staging_releases_claim_without_publishing_bad_hashes() {
    let host = Fixture::new();
    host.edit("path", "old");
    *host.fault.lock().unwrap() = Some(Fault::ChangeFile);
    assert_eq!(host.run("false").unwrap_err().code, "boat_busy");
    assert!(host.session.lock().unwrap()["sync"].is_null());
    assert_eq!(host.run("cat path").unwrap()["result"]["stdout"], "new");
    host.check_baseline();
}

#[test]
fn third_vm_revision_is_reconciled_before_running_command_once() {
    let host = Fixture::new();
    host.edit("base", "initial");
    host.run("true").unwrap();
    let old = host.session.lock().unwrap().clone();
    host.edit("b", "second");
    host.run("true").unwrap();
    fs::write(host.dir.path().join("workspace/b"), "dirty").unwrap();
    *host.session.lock().unwrap() = old;
    host.edit("b", "different");
    let result = host.run("echo ran >> marker && cat b").unwrap();
    assert_eq!(result["result"]["stdout"], "dirty");
    let root = host.dir.path().join("workspace");
    assert_eq!(fs::read_to_string(root.join("marker")).unwrap(), "ran\n");
    assert_eq!(host.files.lock().unwrap()["b"], "dirty");
    host.check_baseline();
}

#[test]
fn diverged_baseline_heals_on_zero_delta_commands() {
    let host = Fixture::new();
    host.edit("base", "initial");
    host.run("true").unwrap();
    {
        let mut state = host.session.lock().unwrap();
        state["diverged_baseline"] = json!({"vm_revision": state["revision"]});
        state["revision"] = json!(digest("old"));
    }
    fs::write(host.dir.path().join("workspace/base"), "dirty").unwrap();
    for _ in 0..2 {
        assert_eq!(host.run("cat base").unwrap()["result"]["stdout"], "dirty");
        assert!(host.session.lock().unwrap()["diverged_baseline"].is_null());
        host.check_baseline();
    }
}

#[test]
fn competing_newer_generation_blocks_stale_reconcile_and_recovery() {
    let host = Fixture::new();
    host.edit("base", "initial");
    host.run("true").unwrap();
    let old = host.session.lock().unwrap().clone();
    host.edit("b", "second");
    host.run("true").unwrap();
    fs::write(host.dir.path().join("workspace/b"), "dirty").unwrap();
    *host.session.lock().unwrap() = old;
    host.edit("b", "different");
    seed_stalled_submitter(&host);

    *host.fault.lock().unwrap() = Some(Fault::BumpGenerationOnNextCas);
    let err = host.run("touch should-not-run").unwrap_err();
    assert_eq!(err.code, "boat_ownership");
    assert_eq!(host.session.lock().unwrap()["generation"], json!(1));
    assert_eq!(host.session.lock().unwrap()["sandbox_id"], json!("vm-next"));
    assert!(!host.dir.path().join("workspace/should-not-run").exists());

    assert_eq!(host.inspect(false).unwrap_err().code, "boat_ownership");
    assert_eq!(
        host.reconcile_ws(json!({
            "session_id": "shared",
            "mode": "safe_recover",
            "expected_vm_revision": Value::Null,
        }))
        .unwrap_err()
        .code,
        "boat_ownership"
    );
}

fn seed_stalled_submitter(host: &Fixture) -> (BoatSessionState, String, String) {
    let stale_payload = json!({
        "initial": false,
        "previous": host.session.lock().unwrap()["revision"],
        "hydration": Value::Null,
        "rehydrate": false,
        "files": {"b": "different"},
        "chunks": [],
        "deleted": [],
    })
    .to_string();
    let stale_rev = digest(stale_payload.as_bytes());
    let stale_key = format!("1x{stale_rev}");
    fs::write(host.dir.path().join(format!("nacho-{stale_key}.json")), &stale_payload).unwrap();
    let mut session = host.session.lock().unwrap();
    session["sync_epoch"] = json!(1);
    session["sync"] = json!({
        "Applying": {
            "since_ms": 0,
            "revision": stale_rev,
            "inputs": {"base": digest("initial"), "b": digest("different")},
            "hydration_signature": Value::Null,
        }
    });
    let stale_bound: BoatSessionState = decode(session.clone()).unwrap();
    (stale_bound, stale_rev, stale_key)
}

#[test]
fn delayed_old_submitter_is_fenced_after_third_revision_recovery() {
    let host = Fixture::new();
    host.edit("base", "initial");
    host.run("true").unwrap();
    let old = host.session.lock().unwrap().clone();
    host.edit("b", "second");
    host.run("true").unwrap();
    fs::write(host.dir.path().join("workspace/b"), "dirty").unwrap();
    *host.session.lock().unwrap() = old;
    let (stale_bound, stale_rev, stale_key) = seed_stalled_submitter(&host);

    host.edit("b", "second");
    host.edit("c", "third");
    let res = host.run("cat b c").unwrap();
    assert_eq!(res["result"]["stdout"], "dirtythird");
    assert!(!host.dir.path().join(format!("nacho-{stale_key}.json")).exists());
    let recovered_state = host.session.lock().unwrap().clone();
    host.check_baseline();

    let cfg: BoatConfig = decode(json!({})).unwrap();
    let err = block_on(sync::apply(
        &host,
        &cfg,
        &stale_bound,
        ("shared", &stale_rev),
        &BTreeMap::new(),
    ))
    .unwrap_err();
    assert!(
        err.message
            .contains("Workspace sync superseded or staging unavailable"),
        "{err:?}"
    );
    assert_eq!(*host.session.lock().unwrap(), recovered_state);
    assert_eq!(fs::read_to_string(host.dir.path().join("workspace/b")).unwrap(), "dirty");
    assert_eq!(fs::read_to_string(host.dir.path().join("workspace/c")).unwrap(), "third");
}

fn setup_unprovable_dirty_workspace(tag: &str) -> (Fixture, String) {
    let host = Fixture::new();
    host.edit("base", "initial");
    host.run("true").unwrap();
    let root = host.dir.path().join("workspace");
    let unknown_rev = digest(tag);
    fs::write(
        host.dir.path().join(".nacho-baseline.json"),
        json!({"revision": unknown_rev, "files": {"base": "initial", "b": "second"}}).to_string(),
    )
    .unwrap();
    fs::write(root.join("b"), "dirty").unwrap();
    fs::write(root.join("notes.txt"), "vm-only").unwrap();
    host.edit("b", "different");
    host.edit("c", "third");
    (host, unknown_rev)
}

#[test]
fn inspect_exports_vm_edits_and_reports_concrete_conflicts() {
    let (host, unknown_rev) = setup_unprovable_dirty_workspace("unprovable-inspect");
    let inspected = host.inspect(true).unwrap();
    assert_eq!(inspected["diverged"], json!(true));
    assert_eq!(inspected["can_safe_recover"], json!(false));
    assert_eq!(inspected["vm_revision"], json!(unknown_rev));
    assert_eq!(inspected["vm_files"]["b"], json!("dirty"));
    assert_eq!(inspected["vm_files"]["notes.txt"], json!("vm-only"));
    assert_eq!(inspected["conflicts"][0]["path"], json!("b"));
    assert_eq!(inspected["conflicts"][0]["reason"], json!("vm_dirty_conflict"));
    assert!(host.reconcile_ws(json!({"session_id": "shared", "mode": "safe_recover"})).is_err());
    assert!(
        host.reconcile_ws(json!({
            "session_id": "shared",
            "mode": "safe_recover",
            "expected_vm_revision": digest("wrong"),
        }))
        .is_err()
    );
}

#[test]
fn safe_recover_blocks_conflicts_and_recovers_preserving_vm_edits() {
    let (host, unknown_rev) = setup_unprovable_dirty_workspace("unprovable-safe-recover");
    let root = host.dir.path().join("workspace");
    let blocked = host
        .reconcile_ws(json!({
            "session_id": "shared",
            "mode": "safe_recover",
            "expected_vm_revision": unknown_rev,
        }))
        .unwrap();
    assert_eq!(blocked["ok"], json!(false));
    assert_eq!(blocked["conflicts"][0]["path"], json!("b"));
    assert_eq!(fs::read_to_string(root.join("b")).unwrap(), "dirty");
    assert!(!root.join("c").exists());

    host.edit("b", "second");
    let recovered = host
        .reconcile_ws(json!({
            "session_id": "shared",
            "mode": "safe_recover",
            "expected_vm_revision": unknown_rev,
        }))
        .unwrap();
    assert_eq!(recovered["ok"], json!(true));
    assert_eq!(fs::read_to_string(root.join("b")).unwrap(), "dirty");
    assert_eq!(fs::read_to_string(root.join("c")).unwrap(), "third");
    assert_eq!(fs::read_to_string(root.join("notes.txt")).unwrap(), "vm-only");
    host.check_baseline();
    assert_eq!(host.run("cat b c notes.txt").unwrap()["result"]["stdout"], "dirtythirdvm-only");
}

#[test]
fn fresh_copy_recovery_preserves_dirty_backup_and_refuses_silent_reset() {
    let host = Fixture::new();
    host.edit("base", "initial");
    host.run("true").unwrap();
    let root = host.dir.path().join("workspace");
    let unknown_rev = digest("unprovable-fresh-copy");
    fs::write(
        host.dir.path().join(".nacho-baseline.json"),
        json!({
            "revision": unknown_rev,
            "files": {"base": "initial", "b": "second"}
        })
        .to_string(),
    )
    .unwrap();
    fs::write(root.join("b"), "dirty").unwrap();
    fs::write(root.join("notes.txt"), "vm-only").unwrap();
    host.edit("b", "different");

    let refused = host
        .reconcile_ws(json!({
            "session_id": "shared",
            "mode": "fresh_copy",
            "expected_vm_revision": unknown_rev,
            "preserve_backup": false,
        }))
        .unwrap();
    assert_eq!(refused["ok"], json!(false));
    assert_eq!(fs::read_to_string(root.join("b")).unwrap(), "dirty");
    assert_eq!(fs::read_to_string(root.join("notes.txt")).unwrap(), "vm-only");

    let recovered = host
        .reconcile_ws(json!({
            "session_id": "shared",
            "mode": "fresh_copy",
            "expected_vm_revision": unknown_rev,
            "preserve_backup": true,
        }))
        .unwrap();
    assert_eq!(recovered["ok"], json!(true));
    let backup_name = Path::new(recovered["backup_path"].as_str().unwrap())
        .file_name()
        .unwrap()
        .to_owned();
    let backup_dir = host.dir.path().join(backup_name);
    assert_eq!(
        fs::read_to_string(backup_dir.join("workspace/b")).unwrap(),
        "dirty"
    );
    assert_eq!(
        fs::read_to_string(backup_dir.join("workspace/notes.txt")).unwrap(),
        "vm-only"
    );
    assert!(backup_dir.join("baseline.json").exists());
    assert_eq!(fs::read_to_string(root.join("b")).unwrap(), "different");
    assert!(!root.join("notes.txt").exists());
    host.check_baseline();
    assert_eq!(host.run("cat b").unwrap()["result"]["stdout"], "different");
}

#[test]
fn reconcile_inspect_and_recovery_never_leak_credentials() {
    let host = Fixture::new();
    host.edit("base", "initial");
    host.run("true").unwrap();
    let unknown_rev = digest("secret-check");
    fs::write(
        host.dir.path().join(".nacho-baseline.json"),
        json!({"revision": unknown_rev, "files": {"base": "initial"}}).to_string(),
    )
    .unwrap();
    host.edit("b", "different");
    let secret = "ngit1_super_secret_token_do_not_leak";
    host.py_envs.lock().unwrap().clear();
    let result = host
        .run_with_env(
            "true",
            json!({"NACHO_GIT_CAPABILITY": secret, "GITHUB_TOKEN": secret}),
        )
        .unwrap();
    assert!(!result.to_string().contains(secret));
    let inspected = host.inspect(true).unwrap();
    assert!(!inspected.to_string().contains(secret));

    let zero_delta = host.run_with_env("true", json!({"GITHUB_TOKEN": secret})).unwrap();
    assert!(!zero_delta.to_string().contains(secret));
    assert!(!json!(*host.events.lock().unwrap()).to_string().contains(secret));

    let recovered = host
        .reconcile_ws(json!({
            "session_id": "shared",
            "mode": "safe_recover",
            "expected_vm_revision": inspected["vm_revision"],
        }))
        .unwrap();
    assert_eq!(recovered["ok"], json!(true));
    assert!(!recovered.to_string().contains(secret));

    for (op, env) in host.py_envs.lock().unwrap().iter() {
        if op == "inspect" || op.starts_with("reconcile") {
            assert!(
                !env.values().any(|value| value.contains(secret)),
                "secret leaked into {op}: {env:?}"
            );
        }
    }
}

#[test]
fn command_rewrite_refreshes_workspace_and_accepts_follow_up_edit() {
    let host = Fixture::new();
    host.edit("tracked", "before");
    host.edit("removed", "old");
    host.run("true").unwrap();
    host.py_envs.lock().unwrap().clear();
    let result = host
        .run_with_env(
            "printf after > tracked; printf new > created; rm removed",
            json!({"GITHUB_TOKEN":"do-not-leak"}),
        )
        .unwrap();
    let changes = json!({"tracked":"after","created":"new"});
    assert_eq!(result["result"]["workspace_committed"], true);
    assert_eq!(result["result"]["file_changes"], changes);
    assert_eq!(result["result"]["deleted_files"], json!(["removed"]));
    assert_eq!(json!(*host.files.lock().unwrap()), changes);
    host.check_baseline();
    {
        let calls = host.py_envs.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].0, "sync_changes");
        assert!(calls.iter().all(|(_, env)| env.is_empty()));
    }
    host.edit("tracked", "third");
    let next = host.run("cat tracked created; test ! -e removed").unwrap();
    assert_eq!(next["result"]["stdout"], "thirdnew");
    assert_eq!(next["result"]["exit_code"], 0);
    host.check_baseline();
}

#[test]
fn concurrent_edit_respects_commit_cas_then_adopts_vm_on_next_command() {
    let host = Fixture::new();
    host.edit("tracked", "before");
    *host.fault.lock().unwrap() = Some(Fault::ConcurrentEdit);
    let result = host.run("printf vm > tracked; printf kept > new").unwrap();
    assert_eq!(result["result"]["file_changes"], json!({"new":"kept"}));
    assert_eq!(host.files.lock().unwrap()["tracked"], "concurrent");
    assert_eq!(host.run("true").unwrap()["result"]["exit_code"], 0);
    assert_eq!(host.files.lock().unwrap()["tracked"], "vm");
    host.check_baseline();
    assert_eq!(
        fs::read_to_string(host.dir.path().join("workspace/tracked")).unwrap(),
        "vm"
    );
}

#[test]
fn transient_commit_failure_keeps_command_and_retries_vm_delta() {
    let host = Fixture::new();
    host.edit("tracked", "before");
    *host.fault.lock().unwrap() = Some(Fault::FailCommit);
    let result = host.run("printf after > tracked; cat tracked").unwrap();
    assert_eq!(result["result"]["stdout"], "after");
    assert_eq!(host.events.lock().unwrap()[0]["phase"], "post_exec_sync");
    assert_eq!(result["result"]["file_changes"], json!({}));
    host.check_baseline();
    let retry = host.run("cat tracked; exit 9").unwrap();
    assert_eq!(retry["result"]["exit_code"], 9);
    assert_eq!(retry["result"]["stdout"], "after");
    assert_eq!(retry["result"]["file_changes"], json!({"tracked":"after"}));
    host.check_baseline();
}

#[test]
fn post_exec_interrupted_publication_reconciles_before_next_edit() {
    let host = Fixture::new();
    host.edit("tracked", "before");
    host.run("true").unwrap();
    *host.fault.lock().unwrap() = Some(Fault::InterruptPublication);
    let result = host.run("printf after > tracked").unwrap();
    assert_eq!(result["result"]["workspace_committed"], true);
    assert_eq!(host.files.lock().unwrap()["tracked"], "after");
    assert_eq!(host.events.lock().unwrap()[0]["phase"], "advance_baseline");
    host.edit("tracked", "next");
    assert_eq!(host.run("cat tracked").unwrap()["result"]["stdout"], "next");
    host.check_baseline();
}

fn busy_config() -> BoatConfig {
    decode(json!({"api_key":"test","deployment_id":"fixture","machine_type":"small"})).unwrap()
}

#[test]
fn tier_increase_on_busy_vm_falls_back() {
    let host = Fixture::new();
    *host.fault.lock().unwrap() = Some(Fault::BusyStop);
    let req = decode(json!({"exec":{"session_id":"shared","code":"printf ran",
        "workspace_deferred":true,"compute_tier":"large"}})).unwrap();
    let res = block_on(execute(&host, req, busy_config(), &mut String::new())).unwrap();
    assert!(host.fault.lock().unwrap().is_none());
    assert_eq!(res["result"]["stdout"], "ran");
    assert_eq!(res["result"]["backend_used"], "boat-small");
}

#[test]
fn background_writer_during_post_exec_never_blocks_next_command() {
    let host = Fixture::new();
    host.run("true").unwrap();
    let mut writer = Command::new("sh")
        .current_dir(host.dir.path().join("workspace"))
        .args(["-c", "i=0; while [ $i -lt 2000 ]; do i=$((i+1)); echo $i > log; echo $i > plan; sleep 0.005; done"])
        .spawn().unwrap();
    let results: Vec<_> = (0..5).map(|_| host.run("sleep 0.02")).collect();
    let _ = writer.kill();
    writer.wait().unwrap();
    for result in results {
        assert_eq!(result.unwrap()["result"]["exit_code"], 0);
    }
    host.run("true").unwrap();
    host.check_baseline();
}

#[test]
fn file_directory_swap_replaces_cleanly_without_traceback() {
    let host = Fixture::new();
    host.run("mkdir log; printf vm > log/x").unwrap();
    host.files.lock().unwrap().remove("log/x");
    host.edit("log", "file");
    assert_eq!(host.run("cat log").unwrap()["result"]["stdout"], "file");
    host.files.lock().unwrap().remove("log");
    host.edit("log/x", "nested");
    assert_eq!(host.run("cat log/x").unwrap()["result"]["stdout"], "nested");
    host.check_baseline();
}

#[test]
fn missing_baseline_keeps_existing_vm_edits() {
    let host = Fixture::new();
    host.edit("log", "before");
    host.run("true").unwrap();
    fs::remove_file(host.dir.path().join(".nacho-baseline.json")).unwrap();
    fs::write(host.dir.path().join("workspace/log"), "vm").unwrap();
    host.edit("log", "vfs");
    assert_eq!(host.run("cat log").unwrap()["result"]["stdout"], "vm");
    host.check_baseline();
}

#[cfg(target_os = "linux")]
fn workspaced_bin() -> std::path::PathBuf {
    static BUILT: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    BUILT
        .get_or_init(|| {
            let bin = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("helper/target/debug/nacho-workspaced");
            if !bin.exists() {
                assert!(
                    Command::new("cargo")
                        .args(["build", "--locked", "--target-dir", "target"])
                        .current_dir("helper")
                        .status()
                        .unwrap()
                        .success()
                );
            }
            bin
        })
        .clone()
}

#[test]
#[cfg(target_os = "linux")]
fn owner_boundary_adopts_disk_and_warm_commands_skip_python() {
    let f = Fixture::new();
    f.run("echo disk > log").unwrap();
    assert!(!f.py_envs.lock().unwrap().is_empty());
    std::os::unix::fs::symlink(workspaced_bin(), f.dir.path().join("owner")).unwrap();
    f.py_envs.lock().unwrap().clear();
    f.edit("log", "stale");
    let mut writer = Command::new("sh")
        .current_dir(f.dir.path().join("workspace"))
        .args([
            "-c",
            "for i in $(seq 100); do echo background >> log; sleep .01; done",
        ])
        .spawn()
        .unwrap();
    let mut seq = 0;
    for _ in 0..5 {
        let res = f.run("echo next >> log; head -1 log").unwrap();
        assert_eq!(res["result"]["stdout"], "disk\n");
        assert_eq!(res["result"]["workspace_epoch"], 1);
        let head = res["result"]["workspace_head_seq"].as_u64().unwrap();
        assert!(head > seq);
        seq = head;
        assert!(
            res["result"]["file_changes"]["log"]
                .as_str()
                .unwrap()
                .starts_with("disk")
        );
    }
    writer.wait().unwrap();
    assert!(f.py_envs.lock().unwrap().is_empty());
}

#[test]
#[cfg(target_os = "linux")]
fn owner_commit_ignores_dirs_and_symlinks_in_deleted_files() {
    let f = Fixture::new();
    fs::create_dir_all(f.dir.path().join("workspace")).unwrap();
    std::os::unix::fs::symlink(workspaced_bin(), f.dir.path().join("owner")).unwrap();
    let first = f
        .run("mkdir -p sub && echo hi > sub/a.txt && ln -s a.txt sub/link")
        .unwrap();
    let deleted = first["result"]["deleted_files"].as_array().unwrap();
    assert!(deleted.is_empty(), "unexpected deleted_files: {deleted:?}");
    assert_eq!(first["result"]["file_changes"]["sub/a.txt"], "hi\n");
    let second = f.run("rm sub/a.txt").unwrap();
    assert_eq!(second["result"]["deleted_files"], json!(["sub/a.txt"]));
}

#[test]
fn missing_owner_preserves_legacy_sync() {
    let host = Fixture::new();
    host.edit("legacy", "before");
    let result = host.run("cat legacy; echo after > legacy").unwrap();
    assert_eq!(result["result"]["stdout"], "before");
    assert!(result["result"].get("workspace_epoch").is_none());
    assert!(!host.py_envs.lock().unwrap().is_empty());
    assert_eq!(host.files.lock().unwrap()["legacy"], "after\n");
}

#[test]
#[cfg(target_os = "linux")]
fn broker_legacy_negotiation_pins_sync_even_if_helper_appears() {
    let host = Fixture::new();
    host.run("echo before > log").unwrap();
    std::os::unix::fs::symlink(workspaced_bin(), host.dir.path().join("owner")).unwrap();
    let code = "echo after > log";
    let req = decode(json!({
        "exec": {"session_id":"shared","code":code,"workspace_deferred":true,"workspace_head_seq":0},
        "git_handle":code
    })).unwrap();
    let result = block_on(execute(
        &host,
        req,
        decode(json!({})).unwrap(),
        &mut String::new(),
    ))
    .unwrap();
    assert!(result["result"].get("workspace_epoch").is_none());
    assert_eq!(host.files.lock().unwrap()["log"], "after\n");
}
