use std::collections::BTreeMap;

use crate::bootstrap::BootstrapFile;
use crate::hydrate::BoatSessionState;

pub(crate) const BIN_DIR: &str = "/tmp/nacho-gh/bin";
const CONFIG_PATH: &str = "/tmp/nacho-gh/config/config.yml";
const SCRIPT_PATH: &str = "/tmp/nacho-gh/bridge.mjs";
const START_PATH: &str = "/tmp/nacho-gh/start.py";
const WRAPPER_PATH: &str = "/tmp/nacho-gh/bin/gh";
const BRIDGE_SOURCE: &str = include_str!("gh_bridge.mjs");
const START_SOURCE: &str = include_str!("gh_start.py");
const WRAPPER_SOURCE: &str = include_str!("gh_wrapper.sh");
const CONFIG_SOURCE: &str = "version: \"1\"\ngit_protocol: https\nprompt: disabled\nhttp_unix_socket: /tmp/nacho-gh/gh.sock\ntelemetry: disabled\n";

const INSTALL_REVISION: &str = "2";
const MAX_ENDPOINT_LEN: usize = 512;

pub(crate) const START_COMMAND: &str = r#"(umask 077 && mkdir -p /tmp/nacho-gh && printf '%s' "$NACHO_GH_PROXY_BASE" > /tmp/nacho-gh/endpoint.tmp && mv -f /tmp/nacho-gh/endpoint.tmp /tmp/nacho-gh/endpoint)
[ -S /tmp/nacho-gh/gh.sock ] || python3 /tmp/nacho-gh/start.py || true
"#;

pub(crate) struct PendingGhInstall {
    pub revision: String,
    pub dirs: Vec<(String, u32)>,
    pub files: Vec<BootstrapFile>,
}

pub(crate) fn endpoint(env: &BTreeMap<String, String>) -> Option<&str> {
    let raw = env.get("NACHO_GH_PROXY_BASE")?.trim();
    if !(raw.starts_with("https://") || raw.starts_with("http://"))
        || raw.len() > MAX_ENDPOINT_LEN
        || raw.chars().any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return None;
    }
    Some(raw)
}

pub(crate) fn pending_install(session: &BoatSessionState) -> Option<PendingGhInstall> {
    if session.gh_bridge_revision == INSTALL_REVISION {
        return None;
    }
    Some(PendingGhInstall {
        revision: INSTALL_REVISION.to_owned(),
        dirs: vec![
            ("/tmp/nacho-gh".to_owned(), 0o700),
            ("/tmp/nacho-gh/config".to_owned(), 0o700),
            ("/tmp/nacho-gh/bin".to_owned(), 0o700),
        ],
        files: vec![
            BootstrapFile {
                path: WRAPPER_PATH.to_owned(),
                mode: 0o700,
                content: WRAPPER_SOURCE.to_owned(),
            },
            BootstrapFile {
                path: CONFIG_PATH.to_owned(),
                mode: 0o600,
                content: CONFIG_SOURCE.to_owned(),
            },
            BootstrapFile {
                path: SCRIPT_PATH.to_owned(),
                mode: 0o600,
                content: BRIDGE_SOURCE.to_owned(),
            },
            BootstrapFile {
                path: START_PATH.to_owned(),
                mode: 0o600,
                content: START_SOURCE.to_owned(),
            },
        ],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    fn env(endpoint: &str) -> BTreeMap<String, String> {
        BTreeMap::from([("NACHO_GH_PROXY_BASE".to_owned(), endpoint.to_owned())])
    }

    #[test]
    fn validates_proxy_endpoint() {
        assert_eq!(
            endpoint(&env("https://example.test/gh/v1/abc")),
            Some("https://example.test/gh/v1/abc")
        );
        for invalid in ["", "ftp://example.test", "https://x y", "https://x/a\nb"] {
            assert_eq!(endpoint(&env(invalid)), None);
        }
        assert_eq!(endpoint(&BTreeMap::new()), None);
    }

    #[test]
    fn wrapper_resolves_repository_and_injects_repo_view_target()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let fake = dir.path().join("gh");
        std::fs::write(&fake, "#!/bin/sh\nprintf '%s\\n' \"$@\"\n")?;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o700))?;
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
        let output = Command::new("sh")
            .current_dir(dir.path())
            .env_remove("GH_REPO")
            .env("NACHO_GH_FALLBACK_REPO", "bound/project")
            .args(["-c", &script, "gh", "repo", "view", "--json", "x"])
            .output()?;
        assert!(output.status.success());
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "repo\nview\noctocat/Hello-World\n--json\nx\n"
        );
        Ok(())
    }

    #[test]
    fn start_command_preserves_caller_umask() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let endpoint = dir.path().join("endpoint");
        let root = dir.path().display().to_string();
        let command = START_COMMAND
            .replace("/tmp/nacho-gh", &root)
            .replace("python3 ", "true ");
        let script = format!("umask 022\n{command}umask\n");
        let output = Command::new("sh")
            .env("NACHO_GH_PROXY_BASE", "https://example.test/gh/v1/abc")
            .args(["-c", &script])
            .output()?;
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "0022");
        assert_eq!(
            std::fs::read_to_string(&endpoint)?,
            "https://example.test/gh/v1/abc"
        );
        let mode = std::fs::metadata(&endpoint)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn start_command_skips_python_when_unix_socket_exists()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let sock = dir.path().join("gh.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&sock)?;
        let marker = dir.path().join("ran");
        let root = dir.path().display().to_string();
        let command = START_COMMAND
            .replace("/tmp/nacho-gh", &root)
            .replace("python3 ", &format!("touch {} # ", marker.display()));
        let output = Command::new("sh")
            .env("NACHO_GH_PROXY_BASE", "https://example.test/gh/v1/abc")
            .args(["-c", &command])
            .output()?;
        assert!(output.status.success());
        assert!(!marker.exists());
        Ok(())
    }
}
