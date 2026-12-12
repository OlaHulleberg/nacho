use std::process::Stdio;
use std::time::Duration;

use nacho_contracts::acp_remote::{
    AcpHarnessProfile, AcpProxyUsageLimitsRes, AcpUsageLimitsProbe,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};

use crate::acp_stdio;
use crate::auth;
use crate::integrations;
use crate::state::ProxyState;
use crate::usage_parse::{
    parse_acp_ext_account_read, parse_control_get_usage, parse_integration_usage_limits,
    parse_jsonrpc_rate_limits,
};

const USAGE_PROBE_TIMEOUT: Duration = Duration::from_secs(12);

pub(crate) async fn probe_usage_limits(
    state: &ProxyState,
    harness: &AcpHarnessProfile,
) -> Result<AcpProxyUsageLimitsRes, String> {
    if !matches!(
        harness.launch.usage_limits_probe,
        AcpUsageLimitsProbe::None
    ) && !auth::binary_exists_with(&harness.command, &harness.launch.extra_path_dirs)
    {
        return Ok(AcpProxyUsageLimitsRes {
            banked_resets: None,
            plan: None,
            windows: Vec::new(),
            detail: Some("Not installed".to_owned()),
        });
    }
    match &harness.launch.usage_limits_probe {
        AcpUsageLimitsProbe::None => Ok(AcpProxyUsageLimitsRes {
            banked_resets: None,
            plan: None,
            windows: Vec::new(),
            detail: Some("Usage limits probe not configured".to_owned()),
        }),
        AcpUsageLimitsProbe::JsonRpcRateLimitsRead { args } => {
            probe_jsonrpc_rate_limits(harness, args).await
        }
        AcpUsageLimitsProbe::ControlGetUsage { args } => {
            probe_control_get_usage(harness, args).await
        }
        AcpUsageLimitsProbe::IntegrationApiGet { path } => {
            probe_integration_api(state, harness, path).await
        }
        AcpUsageLimitsProbe::AcpExtMethod { method } => {
            probe_acp_ext_method(harness, method).await
        }
    }
}

struct UsageProbeChild {
    _child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    stderr: Option<ChildStderr>,
}

fn spawn_usage_probe(
    harness: &AcpHarnessProfile,
    args: &[String],
) -> Result<UsageProbeChild, String> {
    let extra = &harness.launch.extra_path_dirs;
    let program = auth::resolve_binary_with(&harness.command, extra);
    let mut cmd = Command::new(&program);
    cmd.args(args)
        .env("PATH", auth::extended_path_with(extra))
        .env("NO_COLOR", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    auth::apply_saved_env(&mut cmd, &harness.id);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn `{}`: {e}", harness.command))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| "usage probe stdin unavailable".to_owned())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "usage probe stdout unavailable".to_owned())?;
    let stderr = child.stderr.take();
    Ok(UsageProbeChild {
        _child: child,
        stdin,
        lines: BufReader::new(stdout).lines(),
        stderr,
    })
}

async fn write_line(stdin: &mut ChildStdin, payload: &Value) -> Result<(), String> {
    let line = format!("{payload}\n");
    stdin
        .write_all(line.as_bytes())
        .await
        .map_err(|e| format!("failed writing usage probe request: {e}"))?;
    stdin
        .flush()
        .await
        .map_err(|e| format!("failed flushing usage probe request: {e}"))
}

async fn read_stderr_snippet(stderr: &mut Option<ChildStderr>) -> Option<String> {
    let mut pipe = stderr.take()?;
    let mut buf = Vec::new();
    let _ = tokio::time::timeout(Duration::from_millis(200), pipe.read_to_end(&mut buf)).await;
    let text = String::from_utf8_lossy(&buf);
    text.lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .map(|l| l.trim().chars().take(180).collect())
}

async fn wait_matching(
    proc: &mut UsageProbeChild,
    predicate: impl Fn(&Value) -> bool,
) -> Result<Value, String> {
    let future = async {
        loop {
            match proc.lines.next_line().await {
                Ok(Some(raw)) => {
                    if let Ok(val) = serde_json::from_str::<Value>(&raw)
                        && predicate(&val)
                    {
                        return Ok(val);
                    }
                }
                Ok(None) => {
                    let detail = read_stderr_snippet(&mut proc.stderr).await;
                    let msg = match detail {
                        Some(d) => format!("usage probe exited early: {d}"),
                        None => "usage probe exited before responding".to_owned(),
                    };
                    return Err(msg);
                }
                Err(e) => return Err(format!("usage probe read error: {e}")),
            }
        }
    };
    match tokio::time::timeout(USAGE_PROBE_TIMEOUT, future).await {
        Ok(res) => res,
        Err(_) => {
            let detail = read_stderr_snippet(&mut proc.stderr).await;
            Err(match detail {
                Some(d) => format!("usage probe timed out: {d}"),
                None => "usage probe timed out".to_owned(),
            })
        }
    }
}

async fn probe_jsonrpc_rate_limits(
    harness: &AcpHarnessProfile,
    args: &[String],
) -> Result<AcpProxyUsageLimitsRes, String> {
    let mut proc = spawn_usage_probe(harness, args)?;
    let init = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": { "clientInfo": { "name": "nacho-acp-proxy", "version": "0.1.0" } },
    });
    write_line(&mut proc.stdin, &init).await?;
    let _ = wait_matching(&mut proc, |v| v.get("id").and_then(Value::as_u64) == Some(1)).await?;
    let notif = json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized",
        "params": {},
    });
    write_line(&mut proc.stdin, &notif).await?;
    let read_req = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "account/rateLimits/read",
        "params": { "excludeResetCreditDetails": true },
    });
    write_line(&mut proc.stdin, &read_req).await?;
    let resp =
        wait_matching(&mut proc, |v| v.get("id").and_then(Value::as_u64) == Some(2)).await?;
    if let Some(err) = resp.get("error") {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("rateLimits read error");
        return Err(msg.to_owned());
    }
    let result = resp.get("result").cloned().unwrap_or(Value::Null);
    Ok(parse_jsonrpc_rate_limits(&result))
}

async fn probe_control_get_usage(
    harness: &AcpHarnessProfile,
    args: &[String],
) -> Result<AcpProxyUsageLimitsRes, String> {
    let mut proc = spawn_usage_probe(harness, args)?;
    let init = json!({
        "type": "control_request",
        "request_id": "nacho-usage-init",
        "request": { "subtype": "initialize" },
    });
    write_line(&mut proc.stdin, &init).await?;
    let _ = wait_matching(&mut proc, |v| {
        v.get("type").and_then(Value::as_str) == Some("control_response")
            && v.pointer("/response/request_id").and_then(Value::as_str)
                == Some("nacho-usage-init")
    })
    .await?;
    let req = json!({
        "type": "control_request",
        "request_id": "nacho-usage",
        "request": { "subtype": "get_usage", "skip_behaviors": true },
    });
    write_line(&mut proc.stdin, &req).await?;
    let resp = wait_matching(&mut proc, |v| {
        v.get("type").and_then(Value::as_str) == Some("control_response")
            && v.pointer("/response/request_id").and_then(Value::as_str) == Some("nacho-usage")
    })
    .await?;
    if resp.pointer("/response/subtype").and_then(Value::as_str) == Some("error") {
        let msg = resp
            .pointer("/response/error")
            .and_then(Value::as_str)
            .unwrap_or("control get_usage failed");
        return Err(msg.to_owned());
    }
    Ok(parse_control_get_usage(&resp))
}

async fn probe_integration_api(
    state: &ProxyState,
    harness: &AcpHarnessProfile,
    path: &str,
) -> Result<AcpProxyUsageLimitsRes, String> {
    let (status, body) = integrations::get_json_path(state, harness, path).await?;
    if status >= 400 {
        return Err(format!("usage limits endpoint returned HTTP {status}"));
    }
    parse_integration_usage_limits(&body)
}

async fn probe_acp_ext_method(
    harness: &AcpHarnessProfile,
    method: &str,
) -> Result<AcpProxyUsageLimitsRes, String> {
    let mut args = harness.launch.base_args.clone();
    args.extend(harness.args.iter().cloned());
    let mut proc = spawn_usage_probe(harness, &args)?;
    let init = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": acp_stdio::init_params(),
    });
    write_line(&mut proc.stdin, &init).await?;
    let _ = wait_matching(&mut proc, |v| v.get("id").and_then(Value::as_u64) == Some(1)).await?;
    let create = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "session/new",
        "params": { "cwd": std::env::temp_dir().to_string_lossy().into_owned(), "mcpServers": [] },
    });
    write_line(&mut proc.stdin, &create).await?;
    let session_resp =
        wait_matching(&mut proc, |v| v.get("id").and_then(Value::as_u64) == Some(2)).await?;
    if let Some(err) = session_resp.get("error") {
        return Err(format!("ACP session/new failed: {err}"));
    }
    let sid = session_resp
        .pointer("/result/sessionId")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let params = match sid.as_deref() {
        Some(id) => json!({ "sessionId": id }),
        None => json!({}),
    };
    let read = json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": method,
        "params": params,
    });
    write_line(&mut proc.stdin, &read).await?;
    let resp =
        wait_matching(&mut proc, |v| v.get("id").and_then(Value::as_u64) == Some(3)).await?;
    if let Some(id) = sid.as_deref() {
        cleanup_acp_session(&mut proc, id).await;
    }
    if let Some(err) = resp.get("error") {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("ACP extension error");
        return Err(msg.to_owned());
    }
    let result = resp.get("result").cloned().unwrap_or(Value::Null);
    Ok(parse_acp_ext_account_read(&result))
}

async fn cleanup_acp_session(proc: &mut UsageProbeChild, sid: &str) {
    let close = json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "session/close",
        "params": { "sessionId": sid },
    });
    let _ = write_line(&mut proc.stdin, &close).await;
    let del = json!({
        "jsonrpc": "2.0",
        "id": 5,
        "method": "session/delete",
        "params": { "sessionId": sid },
    });
    if write_line(&mut proc.stdin, &del).await.is_ok() {
        let _ = tokio::time::timeout(
            Duration::from_millis(400),
            wait_matching(proc, |v| v.get("id").and_then(Value::as_u64) == Some(5)),
        )
        .await;
    }
}
