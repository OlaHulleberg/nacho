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
    let script = include_str!("workspace.py");
    let output = Command::new("python3")
        .arg("-c")
        .arg(script)
        .arg(root)
        .arg(&operation)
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
fn workspace_script_rejects_conflicts_and_symlinks_and_handles_changed_origin() {
    if !python_available() || !git_available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let (repo, _main, _feature) = fixture_repo(temp.path());
    let remote = repo.to_string_lossy().into_owned();
    let root = temp.path().join("workspace");
    let first = initial_payload(
        json!({"remote_url": remote, "branch": "main"}),
        json!({"a.txt": "one"}),
    );
    let initial = run_workspace(&root, &first, &[]);
    assert!(initial.is_ok(), "{initial:?}");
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

fn install_helper_scripts(helper: &Path, helper_source: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(helper.join("bin")).unwrap();
    std::fs::create_dir_all(helper.join("hooks")).unwrap();
    for (path, content) in [
        (helper.join("bin").join("git"), crate::hydrate::GIT_WRAPPER),
        (
            helper.join("bin").join("git-remote"),
            crate::hydrate::GIT_REMOTE_WRAPPER,
        ),
        (
            helper.join("hooks").join("pre-push"),
            crate::hydrate::PRE_PUSH_HOOK,
        ),
        (helper.join("git_access.py"), helper_source),
    ] {
        std::fs::write(&path, content).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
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

#[cfg(unix)]
#[test]
fn bootstrap_bundle_executes_atomically_with_expected_modes() {
    use std::os::unix::fs::PermissionsExt;
    if !python_available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let bin = root.join("bin");
    let cfg = root.join("config");
    let exe_path = bin.join("tool");
    let secret_path = cfg.join("config.yml");
    let bundle = crate::bootstrap::BootstrapBundle {
        dirs: vec![
            (root.display().to_string(), 0o700),
            (bin.display().to_string(), 0o700),
            (cfg.display().to_string(), 0o700),
        ],
        files: vec![
            crate::bootstrap::BootstrapFile {
                path: exe_path.display().to_string(),
                mode: 0o700,
                content: "#!/bin/sh\necho 'quoted $HOME \"ok\"'\n".to_owned(),
            },
            crate::bootstrap::BootstrapFile {
                path: secret_path.display().to_string(),
                mode: 0o600,
                content: "version: \"1\"\n".to_owned(),
            },
        ],
    };
    let command = crate::bootstrap::build_command(&bundle).unwrap();
    let out = Command::new("sh").args(["-c", &command]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(
        std::fs::read_to_string(&exe_path).unwrap(),
        "#!/bin/sh\necho 'quoted $HOME \"ok\"'\n"
    );
    assert_eq!(std::fs::read_to_string(&secret_path).unwrap(), "version: \"1\"\n");
    assert_eq!(std::fs::metadata(&exe_path).unwrap().permissions().mode() & 0o777, 0o700);
    assert_eq!(std::fs::metadata(&secret_path).unwrap().permissions().mode() & 0o777, 0o600);
}

#[test]
fn workspace_script_falls_back_from_missing_branch_clone_with_shutil() {
    if !python_available() || !git_available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let (repo, main, _feature) = fixture_repo(temp.path());
    let remote = repo.to_string_lossy().into_owned();
    let root = temp.path().join("workspace");
    let result = run_workspace(
        &root,
        &initial_payload(
            json!({"remote_url": remote, "branch": "local-only-branch", "commit": main}),
            json!({}),
        ),
        &[],
    );
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(git(&root, &["branch", "--show-current"]), "local-only-branch");
    assert_eq!(git(&root, &["rev-parse", "HEAD"]), main);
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
