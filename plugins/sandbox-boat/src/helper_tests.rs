#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::json;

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
    let script = concat!(
        r#"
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
"#,
        include_str!("transfer.py")
    );
    let run = |path: &str, truncate: bool| {
        let request = json!({"path":path,"url":"https://unit.invalid/file/test",
            "object":{"size_bytes":524288}});
        Command::new("python3")
            .args(["-I", "-c", script])
            .arg(&root)
            .arg("import_file")
            .env("NACHO_UPLOAD", request.to_string())
            .env("TRUNCATE", if truncate { "1" } else { "" })
            .output()
            .unwrap()
            .status
            .success()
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
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mode = std::fs::metadata(helper.join("bin/git"))
        .unwrap()
        .permissions()
        .mode();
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
        ("GIT_CONFIG_GLOBAL".to_owned(), "/dev/null".to_owned()),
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
    std::fs::write(
        &local_hook,
        "#!/bin/sh\necho local >> \"$LOCAL_HOOK_MARKER\"\n",
    )
    .unwrap();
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
    env.push((
        "FAKE_INTENT_MARKER".to_owned(),
        intent_marker.to_string_lossy().into_owned(),
    ));
    env.push((
        "LOCAL_HOOK_MARKER".to_owned(),
        local_marker.to_string_lossy().into_owned(),
    ));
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
    let denied = run_wrapper_git(
        &helper,
        &repo,
        &["push", "-q", "origin", "feature"],
        &deny_env,
    );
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

#[test]
fn proof_deepens_only_when_remote_ancestry_is_missing() {
    if !python_available() || !git_available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let (_, repo, _) = prepare_local_push_fixture(temp.path());
    let url = format!("file://{}", repo.display());
    git(temp.path(), &["clone", "--depth", "1", &url, "shallow"]);
    let script = r#"
import runpy,sys
env = runpy.run_path(sys.argv[1])
git, prove = env["run_git"], env["prove"]
old, new = sys.argv[2:]
def reject(a,b):
    try:
        prove(a,b)
    except SystemExit:
        return
    raise AssertionError("accepted invalid push")
reject("not-an-oid",new)
reject(new,new)
reject(new,"b"*40)
assert git(["rev-parse","--is-shallow-repository"]).stdout.strip() == b"true"
assert len(prove(old,new)["commits"]) == 2
assert git(["rev-parse","--is-shallow-repository"]).stdout.strip() == b"false"
reject(new,old)
"#;
    let result = Command::new("python3")
        .args(["-I", "-c", script])
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../github/sandbox/git_access.py"))
        .arg(git(&repo, &["rev-parse", "HEAD^"]))
        .arg(git(&repo, &["rev-parse", "HEAD"]))
        .current_dir(temp.path().join("shallow"))
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}
