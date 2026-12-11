use nacho_contracts::projects::{ShellRunReq, ShellRunRes};
use nacho_contracts::sandbox::{SandboxCliAuthState, SandboxConnectProbeRes};
use nacho_contracts::services;
use serde_json::Value;

use crate::host::{Host, call_json};

const FIND_BOAT_BIN: &str = "B=\"\"; \
for p in \"$(command -v boat 2>/dev/null)\" \"$HOME/.ascii/bin/boat\" \"$HOME/.local/bin/boat\" /opt/homebrew/bin/boat /usr/local/bin/boat; do \
  if [ -n \"$p\" ] && [ -x \"$p\" ]; then B=\"$p\"; break; fi; \
done";

pub(crate) async fn probe_connect<H: Host>(host: &H) -> SandboxConnectProbeRes {
    let cmd = format!(
        "if [ -n \"$BOAT_API_KEY\" ]; then printf 'ENV_KEY=1\\n'; fi; \
         {FIND_BOAT_BIN}; \
         if [ -n \"$B\" ]; then printf 'CLI_PATH=%s\\n' \"$B\"; \"$B\" status --json 2>/dev/null || true; printf '\\n'; fi; \
         if [ -f \"$HOME/.config/ascii/boat/config.json\" ]; then printf 'CFG_JSON='; tr -d '\\r\\n' < \"$HOME/.config/ascii/boat/config.json\" 2>/dev/null || true; printf '\\n'; fi"
    );
    let Ok(res) = run_shell(host, &cmd, 8_000).await else {
        return SandboxConnectProbeRes {
            cli_state: SandboxCliAuthState::Unavailable,
            ..SandboxConnectProbeRes::default()
        };
    };
    parse_probe_output(&res.stdout)
}

pub(crate) async fn extract_cli_token<H: Host>(host: &H) -> Result<String, String> {
    let cmd = format!(
        "if [ -n \"$BOAT_API_KEY\" ]; then printf 'KEY=%s\\n' \"$BOAT_API_KEY\"; exit 0; fi; \
         if [ -f \"$HOME/.config/ascii/boat/config.json\" ]; then printf 'CFG='; tr -d '\\r\\n' < \"$HOME/.config/ascii/boat/config.json\" 2>/dev/null || true; printf '\\n'; fi; \
         {FIND_BOAT_BIN}; \
         if [ -n \"$B\" ]; then printf 'CREATE='; \"$B\" api-key create nacho --json --no-update 2>/dev/null | tr -d '\\r\\n' || true; printf '\\n'; else printf 'NO_CLI=1\\n'; fi"
    );
    let res = run_shell(host, &cmd, 15_000).await.map_err(|_| {
        "Local shell is unavailable here; paste a BOAT_API_KEY directly.".to_owned()
    })?;
    if let Some(key) = parse_extracted_token(&res.stdout) {
        return Ok(key);
    }
    if res.stdout.lines().any(|l| l.trim() == "NO_CLI=1") {
        return Err(
            "Boat CLI was not detected. Install it from https://boat.dev/ first, then come back — or paste an API key below."
                .to_owned(),
        );
    }
    Err(
        "Boat CLI is not authenticated yet. Click Run boat login or paste an API key below."
            .to_owned(),
    )
}

pub(crate) async fn run_cli_login<H: Host>(host: &H) -> Result<(), String> {
    let cmd = format!(
        "{FIND_BOAT_BIN}; \
         if [ -z \"$B\" ]; then echo 'BOAT_CLI_NOT_FOUND' >&2; exit 127; fi; \
         \"$B\" login"
    );
    let res = run_shell(host, &cmd, 120_000).await.map_err(|_| {
        "Local shell is unavailable here; paste a BOAT_API_KEY directly.".to_owned()
    })?;
    if res.exit_code == 0 {
        return Ok(());
    }
    if res.stderr.contains("BOAT_CLI_NOT_FOUND") {
        return Err(
            "Boat CLI was not found. Install it from https://boat.dev/ first, then come back."
                .to_owned(),
        );
    }
    let detail = first_nonempty(&[&res.stderr, &res.stdout])
        .unwrap_or("`boat login` exited without completing authentication.");
    Err(format!("Boat CLI login failed: {detail}"))
}

pub(crate) fn parse_probe_output(stdout: &str) -> SandboxConnectProbeRes {
    let has_env = stdout.lines().any(|l| l.trim() == "ENV_KEY=1");
    let has_cli = stdout.lines().any(|l| l.starts_with("CLI_PATH="));
    let cfg_json = stdout
        .lines()
        .find_map(|l| l.strip_prefix("CFG_JSON="))
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    let status_json = stdout
        .lines()
        .filter(|l| !l.starts_with("ENV_KEY=") && !l.starts_with("CLI_PATH=") && !l.starts_with("CFG_JSON="))
        .find_map(|l| serde_json::from_str::<Value>(l.trim()).ok());
    if has_env {
        return authenticated_probe(
            "BOAT_API_KEY was detected in your environment.",
            "Use detected BOAT_API_KEY",
        );
    }
    let status_signed_in = status_json.as_ref().is_some_and(json_signed_in);
    let cfg_has_token = cfg_json.as_ref().and_then(json_token).is_some();
    if status_signed_in || cfg_has_token {
        let detail = status_json
            .as_ref()
            .and_then(json_identity)
            .map_or_else(
                || "Boat CLI is already signed in on this machine.".to_owned(),
                |who| format!("Boat CLI is signed in as {who}."),
            );
        return authenticated_probe(&detail, "Use authenticated Boat CLI");
    }
    if has_cli {
        return SandboxConnectProbeRes {
            cli_state: SandboxCliAuthState::NotAuthenticated,
            cli_label: Some("Boat CLI".to_owned()),
            detail: Some("Boat CLI is installed, but not signed in yet.".to_owned()),
            cli_auth_action: Some("run_cli_auth".to_owned()),
            cli_auth_label: Some("Run boat login".to_owned()),
            ..SandboxConnectProbeRes::default()
        };
    }
    SandboxConnectProbeRes {
        cli_state: SandboxCliAuthState::NotInstalled,
        cli_label: Some("Boat CLI".to_owned()),
        detail: Some(
            "Boat CLI was not detected on this machine. Install it from boat.dev, then come back and click Re-check."
                .to_owned(),
        ),
        install_url: Some("https://boat.dev/".to_owned()),
        install_label: Some("Install from boat.dev".to_owned()),
        install_hint: Some("Or enter a BOAT_API_KEY below if you already have one.".to_owned()),
        ..SandboxConnectProbeRes::default()
    }
}

fn authenticated_probe(detail: &str, button_label: &str) -> SandboxConnectProbeRes {
    SandboxConnectProbeRes {
        cli_state: SandboxCliAuthState::Authenticated,
        cli_label: Some("Boat CLI".to_owned()),
        detail: Some(detail.to_owned()),
        use_cli_action: Some("detect_cli_token".to_owned()),
        use_cli_label: Some(button_label.to_owned()),
        ..SandboxConnectProbeRes::default()
    }
}

pub(crate) fn parse_extracted_token(stdout: &str) -> Option<String> {
    if let Some(key) = stdout
        .lines()
        .find_map(|l| l.strip_prefix("KEY="))
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(key.to_owned());
    }
    for prefix in ["CFG=", "CREATE="] {
        if let Some(tok) = stdout
            .lines()
            .find_map(|l| l.strip_prefix(prefix))
            .and_then(|s| serde_json::from_str::<Value>(s.trim()).ok())
            .and_then(|v| json_token(&v))
        {
            return Some(tok);
        }
    }
    None
}

fn json_signed_in(val: &Value) -> bool {
    val.pointer("/account/signedIn")
        .or_else(|| val.pointer("/account/signed_in"))
        .or_else(|| val.get("signedIn"))
        .or_else(|| val.get("signed_in"))
        .or_else(|| val.get("authenticated"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn json_identity(val: &Value) -> Option<String> {
    for ptr in ["/account/email", "/account/name", "/email", "/user/email"] {
        if let Some(s) = val.pointer(ptr).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn json_token(val: &Value) -> Option<String> {
    for ptr in ["/key", "/apiKey", "/api_key", "/token", "/data/key"] {
        if let Some(s) = val.pointer(ptr).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

async fn run_shell<H: Host>(host: &H, command: &str, timeout_ms: u64) -> Result<ShellRunRes, ()> {
    let req = ShellRunReq {
        cwd: ".".to_owned(),
        command: command.to_owned(),
        timeout_ms: Some(timeout_ms),
        session_id: None,
        stdin: None,
    };
    call_json(host, services::SHELL_LOCAL, "run", &req)
        .await
        .map_err(|_| ())
}

fn first_nonempty<'a>(items: &[&'a str]) -> Option<&'a str> {
    items
        .iter()
        .flat_map(|text| text.lines())
        .map(str::trim)
        .find(|line| !line.is_empty())
}
