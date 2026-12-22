use std::collections::BTreeMap;

use crate::client::{self, BoatConfig};
use crate::host::{Host, HostError};
use crate::hydrate::{BoatSessionState, checked_output};

pub(crate) const BIN_DIR: &str = "/tmp/nacho-gh/bin";
const CONFIG_PATH: &str = "/tmp/nacho-gh/config/config.yml";
const SCRIPT_PATH: &str = "/tmp/nacho-gh/bridge.mjs";
const START_PATH: &str = "/tmp/nacho-gh/start.py";
const WRAPPER_PATH: &str = "/tmp/nacho-gh/bin/gh";
const BRIDGE_SOURCE: &str = include_str!("gh_bridge.mjs");
const START_SOURCE: &str = include_str!("gh_start.py");
const WRAPPER_SOURCE: &str = include_str!("gh_wrapper.sh");
const CONFIG_SOURCE: &str = "version: \"1\"\ngit_protocol: https\nprompt: disabled\nhttp_unix_socket: /tmp/nacho-gh/gh.sock\ntelemetry: disabled\n";

const INSTALL_REVISION: &str = "1";
const MAX_ENDPOINT_LEN: usize = 512;
const CHMOD_COMMAND: &str = "mkdir -p /tmp/nacho-gh/config /tmp/nacho-gh/bin && chmod 700 /tmp/nacho-gh /tmp/nacho-gh/config /tmp/nacho-gh/bin /tmp/nacho-gh/bin/gh && chmod 600 /tmp/nacho-gh/config/config.yml /tmp/nacho-gh/bridge.mjs /tmp/nacho-gh/start.py";

pub(crate) const START_COMMAND: &str = r#"(umask 077 && mkdir -p /tmp/nacho-gh && printf '%s' "$NACHO_GH_PROXY_BASE" > /tmp/nacho-gh/endpoint.tmp && mv -f /tmp/nacho-gh/endpoint.tmp /tmp/nacho-gh/endpoint)
python3 /tmp/nacho-gh/start.py || true
"#;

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

pub(crate) async fn ensure_installed<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    sandbox_id: &str,
    session: &mut BoatSessionState,
) -> Result<(), HostError> {
    if session.gh_bridge_revision == INSTALL_REVISION {
        return Ok(());
    }
    client::write_file(host, cfg, sandbox_id, WRAPPER_PATH, WRAPPER_SOURCE).await?;
    client::write_file(host, cfg, sandbox_id, CONFIG_PATH, CONFIG_SOURCE).await?;
    client::write_file(host, cfg, sandbox_id, SCRIPT_PATH, BRIDGE_SOURCE).await?;
    client::write_file(host, cfg, sandbox_id, START_PATH, START_SOURCE).await?;
    let output = client::run_command(
        host,
        cfg,
        sandbox_id,
        serde_json::json!({ "command": CHMOD_COMMAND, "timeoutSeconds": 30 }),
    )
    .await?;
    checked_output(output)?;
    session.gh_bridge_revision = INSTALL_REVISION.to_owned();
    Ok(())
}
