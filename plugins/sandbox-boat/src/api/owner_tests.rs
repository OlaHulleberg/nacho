#![allow(clippy::unwrap_used, clippy::panic)]

use super::*;
use crate::host::{HostFuture, block_on};
use std::fs;
use std::process::Command;
use std::sync::Mutex;
use tempfile::TempDir;

#[derive(PartialEq, Eq)]
enum Fault {
    Dead,
    Stopped,
    BusyStop,
    ChangeSession,
}

struct Fixture {
    dir: TempDir,
    session: Mutex<Value>,
    git: Mutex<Vec<String>>,
    fault: Mutex<Option<Fault>>,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("workspace")).unwrap();
        std::os::unix::fs::symlink(workspaced_bin(), dir.path().join("owner")).unwrap();
        let now = lease::now_epoch_ms();
        Self {
            dir,
            session: Mutex::new(json!({
                "sandbox_id": "vm", "verified_at_ms": now, "archive_after_ms": now + 1_000_000
            })),
            git: Mutex::default(),
            fault: Mutex::default(),
        }
    }

    fn trigger(&self, fault: Fault) -> bool {
        let mut next = self.fault.lock().unwrap();
        next.take_if(|f| *f == fault).is_some()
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
            state["gh_bridge_revision"] = json!("new-bridge");
        }
        if *state != input["expected"] {
            return Ok(json!(false));
        }
        *state = input["value"].clone();
        Ok(json!(true))
    }

    fn http(&self, input: Value) -> Result<Value, HostError> {
        let body: Value = serde_json::from_str(input["body"].as_str().unwrap()).unwrap();
        let env: BTreeMap<String, String> = body
            .get("env")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let response = self.command(body["command"].as_str().unwrap(), &env)?;
        Ok(json!({"status":200,"body":response.to_string()}))
    }

    fn command(&self, code: &str, env: &BTreeMap<String, String>) -> Result<Value, HostError> {
        if code.contains("nacho-workspaced") && !self.dir.path().join("owner").exists() {
            return Ok(json!({"exitCode":127}));
        }
        let root = self.dir.path().join("workspace");
        let dir = self.dir.path().to_str().unwrap();
        let script = code
            .replace(" /workspace", &format!(" {dir}/alias"))
            .replace("/home/user/.nacho", &format!("{dir}/meta"))
            .replace(WORKSPACE_ROOT, root.to_str().unwrap());
        let mut command = Command::new("sh");
        command.env_clear().env("HOME", dir);
        if self.dir.path().join("owner").exists() {
            command.env("NACHO_WORKSPACED_BIN", self.dir.path().join("owner"));
        }
        let mapped_env = env.iter().map(|(k, v)| {
            (
                k.as_str(),
                v.replace(
                    "https://fixture.test/repo.git",
                    &format!("{dir}/origin.git"),
                )
                .replace(WORKSPACE_ROOT, root.to_str().unwrap())
                .replace("/home/user/.nacho", &format!("{dir}/meta")),
            )
        });
        command
            .env("PATH", std::env::var_os("PATH").unwrap())
            .envs(mapped_env);
        command.current_dir(root);
        let out = command.args(["-c", &script]).output().unwrap();
        Ok(
            json!({"exitCode":out.status.code(), "stdout":String::from_utf8_lossy(&out.stdout),
            "stderr":String::from_utf8_lossy(&out.stderr)}),
        )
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
                (services::STORAGE, "kv_get") if input["namespace"] == NAMESPACE => {
                    Ok(json!({"value":busy_config()}))
                }
                (services::STORAGE, "kv_get") => Ok(json!({"value":*self.session.lock().unwrap()})),
                (services::STORAGE, "kv_compare_put") => self.cas(input),
                (services::STORAGE, "log_read") => Ok(json!({
                    "entries":[{"seq":1,"data":{"expected_epoch":0,"next":{"Bound":"vm"}}}]
                })),
                (services::HTTP, "request") if input["method"] == "GET" => {
                    let cfg = busy_config();
                    let scope =
                        nacho_boat_client::ownership::Scope::new(self, &cfg, Some("shared"))
                            .await?;
                    let state = if self.trigger(Fault::Stopped) {
                        "stopped"
                    } else {
                        "ready"
                    };
                    let row = json!({"id":"vm","state":state,"type":"small","labels":scope.labels(),
                        "archiveAfter":"2099-01-01T00:00:00Z"});
                    Ok(json!({"status":200,"body":row.to_string()}))
                }
                (services::HTTP, "request")
                    if input["url"].as_str().unwrap().ends_with("/stop") =>
                {
                    assert!(self.trigger(Fault::BusyStop));
                    Err(HostError::new("busy", "VM is in use"))
                }
                (services::HTTP, "request") if self.trigger(Fault::Dead) => {
                    Err(HostError::new("boat_not_found", "gone"))
                }
                (services::HTTP, "request") => self.http(input),
                (services::WORKSPACE_GIT, _) => {
                    self.git.lock().unwrap().push(method.into());
                    Ok(json!({}))
                }
                _ => panic!("unexpected call: {service}.{method}"),
            }
        })
    }

    fn emit<'a>(&'a self, _topic: &'a str, _data: Value) -> HostFuture<'a, Result<(), HostError>> {
        Box::pin(async { Ok(()) })
    }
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
fn lease_verification_preserves_concurrent_session_updates() {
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
    assert_eq!(state["gh_bridge_revision"], "new-bridge");
}

fn busy_config() -> BoatConfig {
    decode(json!({"api_key":"test","deployment_id":"fixture","machine_type":"small"})).unwrap()
}

#[test]
fn tier_increase_on_busy_vm_falls_back() {
    let host = Fixture::new();
    *host.fault.lock().unwrap() = Some(Fault::BusyStop);
    let req = decode(json!({"exec":{"session_id":"shared","code":"printf ran",
        "workspace_deferred":true,"compute_tier":"large"}}))
    .unwrap();
    let res = block_on(execute(&host, req, busy_config(), &mut String::new())).unwrap();
    assert!(host.fault.lock().unwrap().is_none());
    assert!(host.session.lock().unwrap()["planned_resize"].is_null());
    assert_eq!(res["result"]["stdout"], "ran");
    assert_eq!(res["result"]["backend_used"], "boat-small");
}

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
fn owner_adopts_existing_disk_and_advances_journal() {
    let f = Fixture::new();
    {
        let mut state = f.session.lock().unwrap();
        state["revision"] = json!("old");
        state["inputs"] = json!({"log":"stale"});
        state["sync"] = json!({"obsolete":{}});
    }
    fs::write(f.dir.path().join("workspace/log"), "disk\n").unwrap();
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
    let state = f.session.lock().unwrap();
    assert!(state.get("sync").is_none());
    assert_eq!(state["owner_seq"], seq);
}

#[test]
fn owner_commit_ignores_dirs_and_symlinks_in_deleted_files() {
    let f = Fixture::new();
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
fn missing_owner_closes_git_access_without_running_command() {
    let f = Fixture::new();
    fs::remove_file(f.dir.path().join("owner")).unwrap();
    assert!(f.run("touch unexpected").is_err());
    assert!(!f.dir.path().join("workspace/unexpected").exists());
    assert_eq!(*f.git.lock().unwrap(), ["begin_git", "finish_git"]);
}

#[test]
fn aliases_report_unattached_then_recover_disk_edits() {
    let f = Fixture::new();
    let call = |method| {
        block_on(dispatch_workspace(
            &f,
            method,
            json!({"session_id":"shared","mode":"old"}),
        ))
        .unwrap()
    };
    assert_eq!(call("inspect_workspace")["available"], false);
    f.run("true").unwrap();
    let before = call("inspect_workspace");
    fs::write(f.dir.path().join("workspace/log"), "external").unwrap();
    let after = call("reconcile_workspace");
    assert_eq!(after["epoch"], 1);
    assert_eq!(after["head_seq"], f.session.lock().unwrap()["owner_seq"]);
    assert!(after["head_seq"].as_u64().unwrap() > before["head_seq"].as_u64().unwrap());
}

fn init_bare_repo(bare: &std::path::Path, seed: &std::path::Path) {
    let run_git = |cwd: &std::path::Path, args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(cwd)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.test")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.test")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    fs::create_dir_all(bare).unwrap();
    fs::create_dir_all(seed).unwrap();
    run_git(bare, &["init", "--bare", "--initial-branch=main"]);
    run_git(seed, &["init", "--initial-branch=main"]);
    fs::write(seed.join("README.md"), "hydrated\n").unwrap();
    run_git(seed, &["add", "README.md"]);
    run_git(seed, &["commit", "-m", "init"]);
    run_git(seed, &["remote", "add", "origin", bare.to_str().unwrap()]);
    run_git(seed, &["push", "origin", "main"]);
}

#[test]
fn boat_normalizes_home_and_hydrates_git_repo_when_bound() {
    let mut synthetic = BTreeMap::from([("HOME".to_owned(), "/workspace".to_owned())]);
    assert_eq!(
        hydrate::merged_env(&synthetic, None)
            .get("HOME")
            .map(String::as_str),
        Some("/home/user")
    );
    synthetic.insert("HOME".to_owned(), "/tmp/custom".to_owned());
    assert_eq!(
        hydrate::merged_env(&synthetic, None)
            .get("HOME")
            .map(String::as_str),
        Some("/tmp/custom")
    );
    let f = Fixture::new();
    let bare = f.dir.path().join("origin.git");
    init_bare_repo(&bare, &f.dir.path().join("seed"));
    let hydration = nacho_contracts::exec::RepoHydration {
        remote_url: Some("https://fixture.test/repo.git".into()),
        branch: Some("main".to_owned()),
        ..Default::default()
    };
    let env = hydrate::merged_env(&BTreeMap::new(), None);
    assert!(
        block_on(crate::repo::ensure_hydrated(
            &f,
            &busy_config(),
            "vm",
            Some(&hydration),
            &env,
        ))
        .unwrap()
    );
    assert_eq!(
        fs::read_to_string(f.dir.path().join("workspace/README.md")).unwrap(),
        "hydrated\n"
    );
    assert!(f.dir.path().join("workspace/.git").is_dir());
    fs::write(f.dir.path().join("workspace/README.md"), "dirty").unwrap();
    assert!(
        !block_on(crate::repo::ensure_hydrated(
            &f,
            &busy_config(),
            "vm",
            Some(&hydration),
            &env,
        ))
        .unwrap()
    );
    assert_eq!(
        fs::read_to_string(f.dir.path().join("workspace/README.md")).unwrap(),
        "hydrated
"
    );
}

#[test]
fn boat_hydrates_incremental_bundle_and_removes_pins_on_error()
-> Result<(), Box<dyn std::error::Error>> {
    let f = Fixture::new();
    let bare = f.dir.path().join("bare");
    let seed = f.dir.path().join("seed");
    let bundle = f.dir.path().join("pending.bundle");
    let root = f.dir.path().join("workspace");
    init_bare_repo(&bare, &seed);
    fs::write(seed.join("README.md"), "pending")?;
    let git = |args: &[&str]| {
        Command::new("git")
            .current_dir(&seed)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.test"])
            .args(args)
            .status()
    };
    assert!(git(&["commit", "-am", "pending"])?.success());
    let path = bundle.to_str().ok_or("bundle")?;
    assert!(git(&["bundle", "create", path, "HEAD", "^HEAD~1"])?.success());
    let data = fs::read(&bundle)?;
    let env = BTreeMap::from([
        (
            "NACHO_HYDRATE_REMOTE".into(),
            bare.to_string_lossy().into_owned(),
        ),
        ("NACHO_HYDRATE_BUNDLE_PATH".into(), path.to_owned()),
        ("NACHO_HYDRATE_WS".into(), WORKSPACE_ROOT.into()),
    ]);
    let hydrate = || {
        f.command(crate::repo::HYDRATE_SCRIPT, &env)
            .map(|out| out["exitCode"] == 0)
    };
    let pins = || {
        Command::new("git")
            .current_dir(&root)
            .args(["for-each-ref", "refs/nacho"])
            .output()
    };
    assert!(matches!(hydrate(), Ok(true)));
    assert_eq!(fs::read_to_string(root.join("README.md"))?, "pending");
    assert!(root.join(".git/refs/remotes/origin/main").exists());
    assert!(pins()?.stdout.is_empty());
    fs::write(&bundle, &data[..data.len() - 32])?;
    assert!(matches!(hydrate(), Ok(false)));
    assert!(pins()?.stdout.is_empty());
    Ok(())
}

#[test]
fn hydration_ignores_foreign_staging_paths_and_rejects_invalid_sources()
-> Result<(), Box<dyn std::error::Error>> {
    let host = Fixture::new();
    let file = host.dir.path().join("untouched");
    fs::write(&file, "keep")?;
    let env = BTreeMap::from([
        (
            "NACHO_HYDRATE_BUNDLE_PATH".into(),
            file.to_string_lossy().into_owned(),
        ),
        ("NACHO_HYDRATE_PREREQUISITES".into(), "*".into()),
    ]);
    let run = |h: Option<&nacho_contracts::exec::RepoHydration>| {
        block_on(crate::repo::ensure_hydrated(
            &host,
            &busy_config(),
            "vm",
            h,
            &env,
        ))
    };
    assert!(matches!(run(None), Ok(false)));
    assert!(file.exists());
    for bad in ["--upload-pack=x", "a:b", "a..b", "a b", "a.lock"] {
        let h = nacho_contracts::exec::RepoHydration {
            branch: Some(bad.into()),
            ..Default::default()
        };
        assert!(run(Some(&h)).is_err());
    }
    Ok(())
}

#[test]
fn capped_machine_skips_resize() {
    let mut cfg = busy_config();
    cfg.available_machine_types = vec!["small".into()];
    let state = BoatSessionState {
        machine_type: "small".into(),
        ..Default::default()
    };
    assert!(!sizing::needs_resize(
        &state,
        nacho_contracts::exec::ComputeTier::Large,
        &cfg
    ));
}

#[test]
fn idle_retirement_never_wakes_a_stopped_vm() {
    let host = Fixture::new();
    host.session.lock().unwrap()["workspace_v2_ready"] = json!(true);
    *host.fault.lock().unwrap() = Some(Fault::Stopped);
    let input = json!({"session_id":"shared", "_idle_handoff":true});
    let error = block_on(owner::dispatch(&host, "workspace_commit", input)).unwrap_err();
    assert_eq!(error.code, "boat_vm_not_ready");
    assert!(host.fault.lock().unwrap().is_none());
}

#[test]
fn failed_hot_rpc_invalidates_the_cached_grant() {
    let host = Fixture::new();
    host.session.lock().unwrap()["workspace_v2_ready"] = json!(true);
    *host.fault.lock().unwrap() = Some(Fault::Dead);
    let input = json!({"session_id":"shared"});
    assert!(block_on(dispatch(&host, SERVICE, "workspace_commit", input)).is_err());
    assert!(host.fault.lock().unwrap().is_none());
    assert_eq!(host.session.lock().unwrap()["verified_at_ms"], 0);
}
