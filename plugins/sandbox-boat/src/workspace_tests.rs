#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::Command;

use base64::Engine as _;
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

fn bundle_b64(repo: &Path, temp: &Path) -> String {
    let bundle = temp.join("repo.bundle");
    git(repo, &["bundle", "create", bundle.to_str().unwrap(), "main"]);
    base64::engine::general_purpose::STANDARD.encode(std::fs::read(bundle).unwrap())
}

fn digest_hex(text: &str) -> String {
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    hasher.update(text.as_bytes());
    format!("{:x}", hasher.finalize())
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
fn workspace_script_bundle_resets_origin_and_keeps_canary_out_of_state() {
    if !python_available() || !git_available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let (repo, _main, _feature) = fixture_repo(temp.path());
    let bundle = bundle_b64(&repo, temp.path());
    let remote = "https://worker.example.test/git/v1/session/owner/repo.git";
    let canary = "ngit1_canary_secret_do_not_persist";
    let root = temp.path().join("workspace");
    let result = run_workspace(
        &root,
        &initial_payload(
            json!({"bundle_base64": bundle, "branch": "main", "remote_url": remote}),
            json!({"new.txt": "hello"}),
        ),
        &[("NACHO_GIT_CAPABILITY", canary)],
    );
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(
        git(&root, &["config", "--get", "remote.origin.url"]),
        remote
    );
    assert_eq!(git(&root, &["config", "--get", "user.name"]), "Nacho");
    assert_eq!(git(&root, &["config", "--get", "user.email"]), "nacho@local");
    assert_eq!(
        git(&root, &["config", "--get", "push.autoSetupRemote"]),
        "true"
    );
    assert_eq!(
        git(&root, &["config", "--get", "branch.main.remote"]),
        "origin"
    );
    assert_eq!(
        git(&root, &["config", "--get", "branch.main.merge"]),
        "refs/heads/main"
    );
    let pushurl = Command::new("git")
        .args(["config", "--get", "remote.origin.pushurl"])
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(!pushurl.status.success());
    assert!(root.join("new.txt").exists());
    let baseline = temp.path().join(".nacho-baseline.json");
    let baseline_text = std::fs::read_to_string(baseline).unwrap();
    assert!(!baseline_text.contains(canary));
    for entry in std::fs::read_dir(temp.path()).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() {
            let bytes = std::fs::read(&path).unwrap_or_default();
            assert!(
                !String::from_utf8_lossy(&bytes).contains(canary),
                "canary leaked into {}",
                path.display()
            );
        }
    }
}

#[test]
fn workspace_script_fetches_missing_pinned_commit_and_rejects_bad_targets() {
    if !python_available() || !git_available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let (repo, _main, feature) = fixture_repo(temp.path());
    let remote = repo.to_string_lossy().into_owned();
    let root = temp.path().join("workspace");
    let result = run_workspace(
        &root,
        &initial_payload(
            json!({"remote_url": remote, "branch": "main", "commit": feature}),
            json!({}),
        ),
        &[("NACHO_GIT_REMOTE_URL", remote.as_str())],
    );
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(git(&root, &["rev-parse", "HEAD"]), feature);
    assert_eq!(
        git(&root, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "main"
    );

    let wrong_temp = tempfile::tempdir().unwrap();
    let (wrong_repo, _, _) = fixture_repo(wrong_temp.path());
    let wrong_remote = wrong_repo.to_string_lossy().into_owned();
    let wrong_root = wrong_temp.path().join("workspace");
    let wrong = run_workspace(
        &wrong_root,
        &initial_payload(
            json!({"remote_url": wrong_remote, "branch": "missing-branch"}),
            json!({}),
        ),
        &[],
    );
    assert!(wrong.is_err());
    assert!(!wrong_root.exists());

    let missing = run_workspace(
        &wrong_temp.path().join("workspace2"),
        &initial_payload(
            json!({"remote_url": wrong_remote, "commit": "f".repeat(40)}),
            json!({"overlay.txt": "kept"}),
        ),
        &[],
    );
    assert!(missing.is_err());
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


#[test]
fn workspace_script_applies_chunked_updates() {
    if !python_available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    let chunk = PathBuf::from(format!("/tmp/nacho-chunk-test-{}.json", std::process::id()));
    std::fs::write(&chunk, r#"{"a.txt":"one","b.txt":"two"}"#).unwrap();
    let payload = json!({
        "initial": true,
        "previous": null,
        "hydration": null,
        "files": {},
        "chunks": [chunk.to_string_lossy()],
        "deleted": []
    });
    let result = run_workspace(&root, &payload, &[]);
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "one");
    assert_eq!(std::fs::read_to_string(root.join("b.txt")).unwrap(), "two");
    assert!(!chunk.exists());
}
