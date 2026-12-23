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
