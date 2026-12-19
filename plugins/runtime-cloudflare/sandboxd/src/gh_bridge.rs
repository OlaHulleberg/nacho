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
