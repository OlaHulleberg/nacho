#![allow(clippy::unwrap_used, clippy::panic)]

use super::*;
use crate::host::{HostFuture, block_on};
use nacho_boat_client::ownership::digest;
use std::fs;
use std::process::Command;
use std::sync::Mutex;
use tempfile::TempDir;

#[derive(PartialEq, Eq)]
enum Fault {
    InterruptPublication,
    ChangeSession,
    ChangeFile,
}

struct Fixture {
    dir: TempDir,
    session: Mutex<Value>,
    files: Mutex<BTreeMap<String, String>>,
    git: Mutex<Vec<String>>,
    fault: Mutex<Option<Fault>>,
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
            fault: Mutex::default(),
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
        let req = decode(json!({
            "exec": {"session_id":"shared","code":code,"workspace_deferred":true},
            "git_handle": code
        }))?;
        block_on(execute(self, req, decode(json!({}))?, &mut String::new()))
    }

    fn cas(&self, input: Value) -> Result<Value, HostError> {
        let mut state = self.session.lock().unwrap();
        if self.trigger(Fault::ChangeSession) {
            state["revision"] = json!(digest("newer"));
            state["inputs"] = json!({"fresh": digest("file")});
            state["gh_bridge_revision"] = json!("new-bridge");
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
            self.command(body["command"].as_str().unwrap())?
        };
        Ok(json!({"status":200,"body":response.to_string()}))
    }

    fn command(&self, code: &str) -> Result<Value, HostError> {
        let root = self.dir.path().join("workspace");
        if code == "printf A" {
            fs::write(root.join("tracked"), "dirty").unwrap();
            self.edit("b", "second");
            assert_eq!(self.run("printf B")?["result"]["stdout"], "B");
        }
        let dir = self.dir.path().to_str().unwrap();
        let script = code
            .replace(WORKSPACE_ROOT, root.to_str().unwrap())
            .replace("/tmp/nacho-", &format!("{dir}/nacho-"))
            .replace("Path(path)", &format!("(Path('{dir}') / Path(path).name)"));
        let mut command = Command::new("sh");
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap());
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
                (services::HTTP, "request") => self.http(input),
                (services::WORKSPACE, _) => Ok(self.workspace(method, input)),
                (services::WORKSPACE_GIT, _) => {
                    self.git.lock().unwrap().push(method.into());
                    Ok(json!({}))
                }
                _ => panic!("unexpected call: {service}.{method}"),
            }
        })
    }

    fn emit<'a>(&'a self, _: &'a str, _: Value) -> HostFuture<'a, Result<(), HostError>> {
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
fn hot_sync_error_is_not_retried_with_a_redeemed_handle() {
    let host = Fixture::new();
    host.edit("tracked", "base");
    host.run("printf dirty > tracked").unwrap();
    host.git.lock().unwrap().clear();
    host.edit("tracked", "conflict");
    let err = host.run("false").unwrap_err();
    assert!(
        err.message.contains("Workspace conflict: tracked"),
        "{err:?}"
    );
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
    host.run("printf dirty > b").unwrap();
    *host.session.lock().unwrap() = previous;
    host.edit("c", "third");
    let result = host.run("cat b c").unwrap();
    assert_eq!(result["result"]["stdout"], "dirtythird");
    host.check_baseline();
}

#[test]
fn unknown_vm_revision_does_not_authorize_a_rebase() {
    let host = Fixture::new();
    host.edit("base", "initial");
    host.run("true").unwrap();
    let path = host.dir.path().join(".nacho-baseline.json");
    let mut baseline: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    baseline["revision"] = json!(digest("unknown"));
    fs::write(&path, baseline.to_string()).unwrap();
    host.edit("c", "third");
    let err = host.run("false").unwrap_err();
    assert!(err.message.contains("Missing or stale workspace baseline"));
    assert!(!host.dir.path().join("workspace/c").exists());
    assert_eq!(fs::read_to_string(path).unwrap(), baseline.to_string());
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
