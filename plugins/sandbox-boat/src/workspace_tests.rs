#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

fn python_available() -> bool {
    Command::new("python3")
        .arg("--version")
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.test")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.test")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn fixture_repo(dir: &Path) -> (PathBuf, String, String) {
    let repo = dir.join("source");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("README.md"), "main\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "main"]);
    let main = git(&repo, &["rev-parse", "HEAD"]);
    git(&repo, &["checkout", "-q", "-b", "feature"]);
    std::fs::write(repo.join("README.md"), "feature\n").unwrap();
    git(&repo, &["commit", "-q", "-am", "feature"]);
    let feature = git(&repo, &["rev-parse", "HEAD"]);
    git(&repo, &["checkout", "-q", "main"]);
    git(&repo, &["config", "uploadpack.allowAnySHA1InWant", "true"]);
    (repo, main, feature)
}

fn digest_hex(text: &str) -> String {
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    hasher.update(text.as_bytes());
    hex_lower(hasher.finalize())
}

fn run_workspace(
    root: &Path,
    payload: &Value,
    env: &[(&str, &str)],
) -> Result<Value, String> {
    let raw = payload.to_string();
    let operation = digest_hex(&raw);
    let staged = PathBuf::from(format!("/tmp/nacho-{operation}.json"));
    std::fs::write(&staged, &raw).unwrap();
    run_operation(root, &operation, env)
}

fn run_operation(
    root: &Path,
    operation: &str,
    env: &[(&str, &str)],
) -> Result<Value, String> {
    let script = include_str!("workspace.py");
    let output = Command::new("python3")
        .arg("-c")
        .arg(script)
        .arg(root)
        .arg(operation)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env_remove("NACHO_GIT_REMOTE_URL")
        .env_remove("NACHO_GIT_CANONICAL_URL")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .envs(env.iter().copied())
        .output()
        .unwrap();
    if !output.status.success() {
        return Err(format!(
            "status {:?}: stderr={} stdout={}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr),
            String::from_utf8_lossy(&output.stdout)
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    if text.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(&text).map_err(|_| text.into_owned())
}

#[cfg(unix)]
#[test]
fn import_confines_streamed_bytes_and_removes_incomplete_files() {
    if !python_available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    std::fs::create_dir(&root).unwrap();
    std::os::unix::fs::symlink(temp.path(), root.join("link")).unwrap();
    let script = concat!(r#"
import http.client, io, os
class Connection:
    def __init__(self, host, port, timeout):
        assert host == 'unit.invalid'
    def request(self, method, path):
        assert method == 'GET' and path == '/file/test'
    def getresponse(self):
        data = bytes(range(256)) * 2048
        response = io.BytesIO(data[:-1] if os.getenv('TRUNCATE') else data)
        response.status = 200
        response.getheader = lambda key: str(len(data))
        return response
    def close(self):
        pass
http.client.HTTPSConnection = Connection
"#, include_str!("workspace.py"));
    let run = |path: &str, truncate: bool| {
        let request = json!({"path":path,"url":"https://unit.invalid/file/test",
            "object":{"size_bytes":524288}});
        Command::new("python3").args(["-I", "-c", script]).arg(&root).arg("import_file")
            .env("NACHO_UPLOAD", request.to_string())
            .env("TRUNCATE", if truncate { "1" } else { "" })
            .output().unwrap().status.success()
    };
    assert!(!run("link/escape", false));
    assert!(!run("../escape", false));
    assert!(!temp.path().join("escape").exists());
    assert!(!run("partial", true));
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
    assert!(run("in/file", false));
    assert!(!run("in/file", false));
    let bytes = std::fs::read(root.join("in/file")).unwrap();
    assert_eq!(bytes.len(), 524288);
    assert!(bytes.iter().enumerate().all(|(i, &b)| b == i as u8));
}

fn initial_payload(hydration: Value, files: Value) -> Value {
    json!({
        "initial": true,
        "previous": null,
        "hydration": hydration,
        "files": files,
        "deleted": []
    })
}

#[test]
fn workspace_recovers_missing_branch_and_rejects_stale_or_unsafe_writes() {
    if !python_available() || !git_available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let (repo, main, _) = fixture_repo(temp.path());
    let remote = repo.to_string_lossy().into_owned();
    let root = temp.path().join("workspace");
    let first = initial_payload(
        json!({"remote_url": remote, "branch": "local-only", "commit": main}),
        json!({"a.txt": "one"}),
    );
    let initial = run_workspace(&root, &first, &[]);
    assert!(initial.is_ok(), "{initial:?}");
    assert_eq!(git(&root, &["branch", "--show-current"]), "local-only");
    assert_eq!(git(&root, &["rev-parse", "HEAD"]), main);
    let revision = digest_hex(&first.to_string());
    let update = json!({
        "initial": false,
        "previous": revision,
        "hydration": null,
        "files": {"a.txt": "two"},
        "deleted": []
    });
    let applied = run_workspace(&root, &update, &[]);
    assert!(applied.is_ok(), "{applied:?}");
    assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "two");
    let conflict = run_workspace(
        &root,
        &json!({
            "initial": false,
            "previous": revision,
            "hydration": null,
            "files": {"a.txt": "three"},
            "deleted": []
        }),
        &[],
    );
    assert!(conflict.is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("/etc/passwd", root.join("link.txt")).unwrap();
        let symlink_update = json!({
            "initial": false,
            "previous": digest_hex(&update.to_string()),
            "hydration": null,
            "files": {"link.txt": "escape"},
            "deleted": []
        });
        assert!(run_workspace(&root, &symlink_update, &[]).is_err());
    }
}

#[test]
fn identical_applies_share_one_manifest_and_preserve_dirty_edits() {
    if !python_available() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("workspace");
    let payload = initial_payload(Value::Null, json!({"file": dir.path()})).to_string();
    let revision = digest_hex(&payload);
    let path = format!("/tmp/nacho-{revision}.json");
    std::fs::write(&path, payload).unwrap();
    std::thread::scope(|scope| {
        let first = scope.spawn(|| run_operation(&root, &revision, &[]));
        run_operation(&root, &revision, &[]).unwrap();
        first.join().unwrap().unwrap();
    });
    std::fs::write(root.join("file"), "dirty").unwrap();
    run_operation(&root, &revision, &[]).unwrap();
    assert_eq!(std::fs::read_to_string(root.join("file")).unwrap(), "dirty");
    assert!(!Path::new(&path).exists());
}

#[test]
fn reconciliation_fences_an_unstarted_apply_without_resetting_the_checkout() {
    if !python_available() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("workspace");
    let first = initial_payload(Value::Null, json!({"file": dir.path()}));
    run_workspace(&root, &first, &[]).unwrap();
    let previous = digest_hex(&first.to_string());
    let payload = json!({
        "initial": false, "previous": previous, "hydration": null, "files": {"other": "late"}
    }).to_string();
    let revision = digest_hex(&payload);
    std::fs::write(format!("/tmp/nacho-{revision}.json"), payload).unwrap();
    let observed = run_operation(&root, &format!("reconcile{revision}"), &[]).unwrap();
    assert_eq!(observed, previous);
    assert!(run_operation(&root, &revision, &[]).is_err());
    assert!(!root.join("other").exists());
    assert!(root.join("file").exists());
}

fn install_helper_scripts(helper: &Path, helper_source: &str) {
    use std::os::unix::fs::PermissionsExt;
    let access = nacho_contracts::workspace_git::WorkspaceGitAccessRes {
        helper_version: "fixture".into(),
        helper_source: helper_source.into(),
        ..Default::default()
    };
    let install = crate::hydrate::pending_helper_install(&access, &Default::default())
        .unwrap()
        .unwrap();
    let bundle = crate::bootstrap::BootstrapBundle {
        dirs: install.dirs,
        files: install.files,
    };
    let script = crate::bootstrap::build_command(&bundle)
        .unwrap()
        .replace("/tmp/nacho-git/fixture", helper.to_str().unwrap());
    let output = Command::new("sh").args(["-c", &script]).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let mode = std::fs::metadata(helper.join("bin/git")).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
}

fn helper_env(helper: &Path, proxy_base: &str) -> Vec<(String, String)> {
    vec![
        (
            "NACHO_GIT_HELPER_PATH".to_owned(),
            helper.join("git_access.py").to_string_lossy().into_owned(),
        ),
        ("NACHO_GIT_PROXY_BASE".to_owned(), proxy_base.to_owned()),
        (
            "NACHO_GIT_CAPABILITY".to_owned(),
            format!("ngit1_{}", "a".repeat(64)),
        ),
        ("GIT_CONFIG_NOSYSTEM".to_owned(), "1".to_owned()),
        (
            "GIT_CONFIG_GLOBAL".to_owned(),
            "/dev/null".to_owned(),
        ),
    ]
}

fn run_wrapper_git(
    helper: &Path,
    root: &Path,
    args: &[&str],
    env: &[(String, String)],
) -> std::process::Output {
    let mut command = Command::new(helper.join("bin").join("git"));
    command
        .args(args)
        .current_dir(root)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.test")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.test")
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    command.output().unwrap()
}

fn prepare_local_push_fixture(temp: &Path) -> (PathBuf, PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let helper = temp.join("helper");
    let source = r#"import os
import sys
if len(sys.argv) > 1 and sys.argv[1] == "pre-push":
    with open(os.environ["FAKE_INTENT_MARKER"], "w") as handle:
        handle.write(sys.stdin.read())
    sys.exit(int(os.environ.get("FAKE_INTENT_STATUS", "0")))
sys.exit(0)
"#;
    install_helper_scripts(&helper, source);
    let repo = temp.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("a.txt"), "one\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "first"]);
    git(&repo, &["checkout", "-q", "-b", "feature"]);
    std::fs::write(repo.join("a.txt"), "two\n").unwrap();
    git(&repo, &["commit", "-q", "-am", "second"]);
    let bare = temp.join("origin.git");
    git(temp, &["init", "-q", "--bare", bare.to_str().unwrap()]);
    git(&repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
    std::fs::create_dir_all(repo.join(".git").join("hooks")).unwrap();
    let local_hook = repo.join(".git").join("hooks").join("pre-push");
    std::fs::write(&local_hook, "#!/bin/sh\necho local >> \"$LOCAL_HOOK_MARKER\"\n").unwrap();
    std::fs::set_permissions(&local_hook, std::fs::Permissions::from_mode(0o700)).unwrap();
    (helper, repo, bare)
}

#[test]
fn git_wrapper_chains_local_prepush_runs_intent_and_rewrites_remote() {
    if !python_available() || !git_available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let (helper, repo, _bare) = prepare_local_push_fixture(temp.path());
    let intent_marker = temp.path().join("intent.txt");
    let local_marker = temp.path().join("local.txt");
    let mut env = helper_env(&helper, "https://worker.example/git/v1/do");
    env.push(("FAKE_INTENT_MARKER".to_owned(), intent_marker.to_string_lossy().into_owned()));
    env.push(("LOCAL_HOOK_MARKER".to_owned(), local_marker.to_string_lossy().into_owned()));
    let output = run_wrapper_git(&helper, &repo, &["push", "-q", "origin", "feature"], &env);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(local_marker.exists());
    let intent = std::fs::read_to_string(&intent_marker).unwrap();
    assert!(intent.contains("refs/heads/feature"), "{intent}");

    let mut deny_env = env.clone();
    deny_env.push(("FAKE_INTENT_STATUS".to_owned(), "1".to_owned()));
    std::fs::write(repo.join("a.txt"), "three\n").unwrap();
    git(&repo, &["commit", "-q", "-am", "third"]);
    let denied = run_wrapper_git(&helper, &repo, &["push", "-q", "origin", "feature"], &deny_env);
    assert!(!denied.status.success());

    git(
        &repo,
        &[
            "remote",
            "set-url",
            "origin",
            "https://worker.example/git/v1/do/owner/repo.git",
        ],
    );
    let remote = run_wrapper_git(&helper, &repo, &["remote", "-v"], &env);
    assert!(remote.status.success());
    let text = String::from_utf8_lossy(&remote.stdout);
    assert!(text.contains("https://github.com/owner/repo.git"), "{text}");
    assert!(!text.contains("worker.example"), "{text}");
}

fn hex_lower(bytes: impl AsRef<[u8]>) -> String {
    use std::fmt::Write as _;
    let bytes = bytes.as_ref();
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

#[test]
fn inspect_and_safe_recover_enforce_expected_revision_and_preserve_dirty_edits() {
    if !python_available() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("workspace");
    let first = initial_payload(Value::Null, json!({"a.txt": "one", "b.txt": "two"}));
    run_workspace(&root, &first, &[]).unwrap();
    let rev = digest_hex(&first.to_string());
    std::fs::write(root.join("b.txt"), "dirty-b").unwrap();
    std::fs::write(root.join("extra.txt"), "vm-extra").unwrap();

    let inspected = run_operation(&root, "inspect", &[("NACHO_INSPECT_CONTENTS", "1")]).unwrap();
    assert_eq!(inspected["vm_revision"], rev);
    assert_eq!(inspected["vm_files"]["b.txt"], "dirty-b");
    assert_eq!(inspected["vm_files"]["extra.txt"], "vm-extra");

    let bad_expected = json!({
        "initial": false, "previous": rev, "hydration": Value::Null, "files": {"c.txt": "three"}, "deleted": [],
        "recovery": {"mode": "safe_recover", "expected_vm_revision": digest_hex("stale"),
                     "preserved_hashes": {}, "expected_base_hashes": {"c.txt": Value::Null}}
    });
    assert!(run_workspace(&root, &bad_expected, &[]).is_err());
    assert!(!root.join("c.txt").exists());

    let safe = json!({
        "initial": false, "previous": rev, "hydration": Value::Null, "files": {"c.txt": "three"}, "deleted": [],
        "recovery": {"mode": "safe_recover", "expected_vm_revision": rev,
                     "preserved_hashes": {"a.txt": digest_hex("one"), "b.txt": digest_hex("two")},
                     "expected_base_hashes": {"c.txt": Value::Null}}
    });
    run_workspace(&root, &safe, &[]).unwrap();
    assert_eq!(std::fs::read_to_string(root.join("b.txt")).unwrap(), "dirty-b");
    assert_eq!(std::fs::read_to_string(root.join("c.txt")).unwrap(), "three");
}

#[test]
fn fresh_copy_refuses_dirty_without_backup_and_preserves_backup_atomically() {
    if !python_available() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("workspace");
    let first = initial_payload(Value::Null, json!({"a.txt": "one", "b.txt": "two"}));
    run_workspace(&root, &first, &[]).unwrap();
    let rev = digest_hex(&first.to_string());
    std::fs::write(root.join("b.txt"), "dirty-b").unwrap();

    let unsafe_fresh = json!({
        "initial": true, "previous": Value::Null, "hydration": Value::Null, "files": {"a.txt": "fresh"}, "deleted": [],
        "recovery": {"mode": "fresh_copy", "expected_vm_revision": rev, "preserve_backup": false, "backup_name": Value::Null}
    });
    assert!(run_workspace(&root, &unsafe_fresh, &[]).is_err());
    assert_eq!(std::fs::read_to_string(root.join("b.txt")).unwrap(), "dirty-b");

    let fresh = json!({
        "initial": true, "previous": Value::Null, "hydration": Value::Null, "files": {"a.txt": "fresh"}, "deleted": [],
        "recovery": {"mode": "fresh_copy", "expected_vm_revision": rev, "preserve_backup": true, "backup_name": "workspace-recovery-test"}
    });
    run_workspace(&root, &fresh, &[]).unwrap();
    assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "fresh");
    assert!(!root.join("b.txt").exists());
    let backup = dir.path().join("workspace-recovery-test");
    assert_eq!(std::fs::read_to_string(backup.join("workspace/b.txt")).unwrap(), "dirty-b");
    assert!(backup.join("baseline.json").exists());
}

#[cfg(unix)]
#[test]
fn sync_changes_only_reports_changed_regular_text_and_real_deletions() {
    use std::fs;
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    let files = json!({
        "keep":"same", "edit":"before", "remove":"gone", "binary":"text",
        "link":"text", "dangling":"text", "oversized":"text"
    });
    let initial = initial_payload(Value::Null, files);
    run_workspace(&root, &initial, &[]).unwrap();
    for dir in [
        "target",
        ".git",
        "node_modules",
        "dist",
        "build",
        ".wrangler",
    ] {
        fs::create_dir(root.join(dir)).unwrap();
        fs::write(root.join(dir).join("ignored"), "generated").unwrap();
    }
    for (path, target) in [("link", "keep"), ("dangling", "missing")] {
        fs::remove_file(root.join(path)).unwrap();
        symlink(target, root.join(path)).unwrap();
    }
    fs::write(root.join("binary"), b"x\0y").unwrap();
    fs::write(root.join("oversized"), vec![b'x'; 512 * 1024 + 1]).unwrap();
    fs::remove_file(root.join("remove")).unwrap();
    fs::write(root.join("edit"), "after").unwrap();
    fs::write(root.join("new"), "created").unwrap();
    let delta = run_operation(&root, "sync_changes", &[]).unwrap();
    assert_eq!(delta["revision"], digest_hex(&initial.to_string()));
    assert_eq!(delta["files"], json!({"edit":"after","new":"created"}));
    assert_eq!(delta["deleted_files"], json!(["remove"]));
    let raw = fs::read(temp.path().join(".nacho-stat-cache.json")).unwrap();
    let cache: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(cache["keep"][4], "$B");
    assert!(cache["binary"][4]["binary"].is_string());
    assert_eq!(run_operation(&root, "sync_changes", &[]).unwrap(), delta);
}

#[test]
fn capped_changes_do_not_become_deletions() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    let initial = initial_payload(Value::Null, json!({"a":"","b":"","c":"","d":"","e":""}));
    run_workspace(&root, &initial, &[]).unwrap();
    for name in ["a", "b", "c", "d", "e"] {
        std::fs::write(root.join(name), vec![b'x'; 512 * 1024]).unwrap();
    }
    let delta = run_operation(&root, "sync_changes", &[]).unwrap();
    assert_eq!(delta["files"].as_object().unwrap().len(), 4);
    assert_eq!(delta["deleted_files"], json!([]));
}

#[test]
fn baseline_only_verifies_disk_preserves_mtime_and_prunes_only_changed_cache_entries() {
    use std::fs;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    let initial = initial_payload(Value::Null, json!({"a":"old","b":"same","c":"delete"}));
    run_workspace(&root, &initial, &[]).unwrap();
    run_operation(&root, "sync_changes", &[]).unwrap();
    fs::write(root.join("a"), "after").unwrap();
    let modified = || fs::metadata(root.join("a")).unwrap().modified().unwrap();
    let before = modified();
    let mut update = json!({
        "initial":false,"hydration":null,"baseline_only":true,
        "previous":digest_hex(&initial.to_string()),
        "baseline_hashes":{"a":digest_hex("wrong")},"deleted":["c"]
    });
    let result = run_workspace(&root, &update, &[]).unwrap();
    assert_eq!(result["adopted"], json!(["a", "c"]));
    let pending = run_operation(&root, "sync_changes", &[]).unwrap();
    assert_eq!(pending["files"], json!({"a":"after","c":"delete"}));
    update["previous"] = json!(digest_hex(&update.to_string()));
    update["baseline_hashes"]["a"] = json!(digest_hex("after"));
    fs::remove_file(root.join("c")).unwrap();
    run_workspace(&root, &update, &[]).unwrap();
    assert_eq!(modified(), before);
    let raw = fs::read(temp.path().join(".nacho-stat-cache.json")).unwrap();
    let cache: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(cache["b"][4], "$B");
    assert_eq!(cache.as_object().unwrap().len(), 1);
    let delta = run_operation(&root, "sync_changes", &[]).unwrap();
    assert_eq!(delta["files"], json!({}));
    assert_eq!(delta["deleted_files"], json!([]));
}

#[test]
fn baseline_only_rejects_even_a_provable_legacy_successor() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    let initial = initial_payload(Value::Null, json!({"a":"same"}));
    run_workspace(&root, &initial, &[]).unwrap();
    let mut update = json!({
        "initial":false,"hydration":null,"baseline_only":true,
        "previous":digest_hex(&initial.to_string()),
        "baseline_hashes":{"a":digest_hex("same")},"deleted":[],
        "files":{"a":"same"}
    });
    run_workspace(&root, &update, &[]).unwrap();
    update["files"]["b"] = json!("other");
    let err = run_workspace(&root, &update, &[]).unwrap_err();
    assert!(err.contains("Missing or stale workspace baseline"));
    assert!(!root.join("b").exists());
}
