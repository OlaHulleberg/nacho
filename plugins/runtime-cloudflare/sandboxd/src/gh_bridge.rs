use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};

const ROOT: &str = "/tmp/nacho-gh";
const CONFIG_DIR: &str = "/tmp/nacho-gh/config";
const CONFIG_PATH: &str = "/tmp/nacho-gh/config/config.yml";
const SOCKET: &str = "/tmp/nacho-gh/gh.sock";
const ENDPOINT: &str = "/tmp/nacho-gh/endpoint";
const SCRIPT: &str = "/tmp/nacho-gh/bridge.mjs";
const BRIDGE_SOURCE: &str = include_str!("gh_bridge.mjs");
const BIN_DIR: &str = "/tmp/nacho-gh/bin";
const GH_WRAPPER: &str = "/tmp/nacho-gh/bin/gh";
const WRAPPER_SOURCE: &str = include_str!("gh_wrapper.sh");

const CONFIG_SOURCE: &str = "version: \"1\"\ngit_protocol: https\nprompt: disabled\nhttp_unix_socket: /tmp/nacho-gh/gh.sock\ntelemetry: disabled\n";

fn write_private(path: &str, content: &str) {
    let _ = fs::write(path, content);
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
}

fn write_executable(path: &str, content: &str) {
    let _ = fs::write(path, content);
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
}

fn ensure_dir(path: &str) {
    if let Some(parent) = Path::new(path).parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::create_dir_all(path);
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
}

pub fn ensure_ready() {
    ensure_dir(ROOT);
    ensure_dir(CONFIG_DIR);
    ensure_dir(BIN_DIR);
    if fs::read_to_string(GH_WRAPPER).ok().as_deref() != Some(WRAPPER_SOURCE) {
        write_executable(GH_WRAPPER, WRAPPER_SOURCE);
    }
    if fs::read_to_string(CONFIG_PATH).ok().as_deref() != Some(CONFIG_SOURCE) {
        write_private(CONFIG_PATH, CONFIG_SOURCE);
    }
    if fs::read_to_string(SCRIPT).ok().as_deref() != Some(BRIDGE_SOURCE) {
        write_private(SCRIPT, BRIDGE_SOURCE);
    }
    let _ = fs::remove_file(SOCKET);
    let _ = Command::new("node")
        .arg(SCRIPT)
        .arg(SOCKET)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

pub fn configure(env: &BTreeMap<String, String>) {
    let Some(raw) = env
        .get("NACHO_GH_PROXY_BASE")
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
    else {
        return;
    };
    if !(raw.starts_with("https://") || raw.starts_with("http://"))
        || raw.len() > 512
        || raw.chars().any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return;
    }
    ensure_dir(ROOT);
    if fs::read_to_string(ENDPOINT).ok().as_deref() == Some(raw) {
        return;
    }
    write_private(ENDPOINT, raw);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_repo_then_clone_remote_then_workspace_fallback()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let run = |explicit: &str| -> std::io::Result<String> {
            let script = WRAPPER_SOURCE.replace("exec /usr/bin/gh", "printf '%s' \"$GH_REPO\"");
            let output = Command::new("sh")
                .current_dir(dir.path())
                .env("GH_REPO", explicit)
                .env("NACHO_GH_FALLBACK_REPO", "bound/project")
                .args(["-c", &script])
                .output()?;
            assert!(output.status.success());
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        };
        assert_eq!(run("")?, "bound/project");
        let git = |args: &[&str]| -> std::io::Result<()> {
            assert!(
                Command::new("git")
                    .current_dir(dir.path())
                    .args(args)
                    .status()?
                    .success()
            );
            Ok(())
        };
        git(&["init", "-q"])?;
        assert_eq!(run("")?, "bound/project");
        git(&["remote", "add", "origin", "git@github.com:another/repo.git"])?;
        assert_eq!(run("")?, "another/repo");
        assert_eq!(run("manual/override")?, "manual/override");
        git(&[
            "remote",
            "set-url",
            "origin",
            "https://example.com/git/v1/id/other/fork.git",
        ])?;
        assert_eq!(run("")?, "other/fork");
        git(&[
            "remote",
            "set-url",
            "origin",
            "https://example.com/unrelated.git",
        ])?;
        assert_eq!(run("")?, "");
        Ok(())
    }

    fn repo_view_output(
        dir: &Path,
        script: &str,
        args: &[&str],
    ) -> Result<String, Box<dyn std::error::Error>> {
        let output = Command::new("sh")
            .current_dir(dir)
            .env_remove("GH_REPO")
            .env("NACHO_GH_FALLBACK_REPO", "bound/project")
            .args(["-c", script, "gh"])
            .args(args)
            .output()?;
        assert!(output.status.success());
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    #[test]
    fn repo_view_uses_resolved_repository_when_omitted() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let fake = dir.path().join("gh");
        fs::write(&fake, "#!/bin/sh\nprintf '%s\\n' \"$@\"\n")?;
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o700))?;
        let script =
            WRAPPER_SOURCE.replace("exec /usr/bin/gh", &format!("exec {}", fake.display()));
        for args in [
            &["init", "-q"][..],
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/octocat/Hello-World.git",
            ][..],
        ] {
            assert!(
                Command::new("git")
                    .current_dir(dir.path())
                    .args(args)
                    .status()?
                    .success()
            );
        }
        assert_eq!(
            repo_view_output(dir.path(), &script, &["repo", "view", "--json", "x"])?,
            "repo\nview\noctocat/Hello-World\n--json\nx\n"
        );
        assert_eq!(
            repo_view_output(
                dir.path(),
                &script,
                &["repo", "view", "--branch", "main", "--json", "x"],
            )?,
            "repo\nview\noctocat/Hello-World\n--branch\nmain\n--json\nx\n"
        );
        assert_eq!(
            repo_view_output(dir.path(), &script, &["repo", "view", "other/repo", "--json", "x"])?,
            "repo\nview\nother/repo\n--json\nx\n"
        );
        assert_eq!(
            repo_view_output(dir.path(), &script, &["pr", "list"])?,
            "pr\nlist\n"
        );
        Ok(())
    }
}
