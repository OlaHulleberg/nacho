use std::time::Duration;

use nacho_contracts::services;
use serde_json::{Value, json};

use crate::harness::driver::{AppDriver, ObserveView};
use crate::harness::wasm_plugins::{
    ACP_HARNESS_CODEX_WASM, ACP_REMOTE_WASM, RUNTIME_CLOUDFLARE_WASM, build_wasm_bytes,
};

pub enum CommandOutcome {
    Reply(Value),
    Quit(Value),
}

pub async fn execute_command(
    driver: &mut AppDriver,
    mode_label: &str,
    raw: &str,
) -> Result<CommandOutcome, String> {
    let val: Value =
        serde_json::from_str(raw).map_err(|e| format!("invalid JSON command: {e}"))?;
    let cmd = val["cmd"]
        .as_str()
        .ok_or_else(|| "missing string field 'cmd'".to_owned())?;
    match cmd {
        "status" => Ok(CommandOutcome::Reply(handle_status(driver, mode_label).await?)),
        "observe" => {
            let view = ObserveView::parse(val["view"].as_str().unwrap_or("summary"));
            let data = driver.observe(view).await?;
            Ok(CommandOutcome::Reply(json!({ "ok": true, "data": data })))
        }
        "act" => handle_act(driver, &val).await,
        "call" => handle_call(driver, &val).await,
        "onboard_cloud" => handle_onboard(driver).await,
        "wait" => handle_wait(driver, &val).await,
        "diagnostics" => handle_diagnostics(driver, &val),
        "load_wasm" => handle_load_wasm(driver, &val).await,
        "restart" => {
            driver.restart().await?;
            let summary = driver.observe(ObserveView::Summary).await?;
            Ok(CommandOutcome::Reply(
                json!({ "ok": true, "restarted": true, "summary": summary }),
            ))
        }
        "quit" | "exit" => Ok(CommandOutcome::Quit(json!({ "ok": true, "quit": true }))),
        other => Err(format!("unknown command '{other}'")),
    }
}

async fn handle_status(driver: &AppDriver, mode_label: &str) -> Result<Value, String> {
    let summary = driver.observe(ObserveView::Summary).await?;
    let cloud_url = driver.cloud().map(|c| c.http_base());
    Ok(json!({
        "ok": true,
        "mode": mode_label,
        "profile_dir": driver.profile_dir,
        "db_path": driver.db_path,
        "diagnostics_path": driver.diagnostics.path(),
        "mock_cloud_http": cloud_url,
        "summary": summary,
    }))
}

async fn handle_act(driver: &AppDriver, val: &Value) -> Result<CommandOutcome, String> {
    let service = val["service"]
        .as_str()
        .ok_or_else(|| "act requires string 'service'".to_owned())?;
    let action_id = val["action_id"]
        .as_str()
        .ok_or_else(|| "act requires string 'action_id'".to_owned())?;
    let payload = val.get("payload").cloned().unwrap_or_else(|| json!({}));
    let data = driver.act(service, action_id, payload).await?;
    Ok(CommandOutcome::Reply(json!({ "ok": true, "data": data })))
}

async fn handle_call(driver: &AppDriver, val: &Value) -> Result<CommandOutcome, String> {
    let service = val["service"]
        .as_str()
        .ok_or_else(|| "call requires string 'service'".to_owned())?;
    let method = val["method"]
        .as_str()
        .ok_or_else(|| "call requires string 'method'".to_owned())?;
    let input = val.get("input").cloned().unwrap_or(Value::Null);
    let data = driver.call(service, method, input).await?;
    Ok(CommandOutcome::Reply(json!({ "ok": true, "data": data })))
}

async fn handle_onboard(driver: &AppDriver) -> Result<CommandOutcome, String> {
    driver.complete_cloud_onboarding().await?;
    let _ = driver
        .call(services::ACP_REMOTE, "list", json!({ "force": true }))
        .await?;
    let summary = driver.observe(ObserveView::Summary).await?;
    Ok(CommandOutcome::Reply(
        json!({ "ok": true, "summary": summary }),
    ))
}

async fn handle_wait(driver: &AppDriver, val: &Value) -> Result<CommandOutcome, String> {
    let kind = val["kind"]
        .as_str()
        .ok_or_else(|| "wait requires string 'kind'".to_owned())?;
    let timeout = Duration::from_millis(val["timeout_ms"].as_u64().unwrap_or(10_000));
    let min = usize::try_from(val["min"].as_u64().unwrap_or(1)).unwrap_or(1);
    let data = match kind {
        "providers_ready" => {
            driver
                .wait_for(timeout, "providers_ready", || async {
                    let ready = driver.ready_providers().await?;
                    Ok((ready.len() >= min).then_some(json!({ "ready_providers": ready })))
                })
                .await?
        }
        "threads" => {
            driver
                .wait_for(timeout, "threads", || async {
                    let sidebar = driver.observe(ObserveView::Sidebar).await?;
                    let count = sidebar["threads"].as_array().map_or(0, Vec::len);
                    Ok((count >= min).then_some(sidebar))
                })
                .await?
        }
        "onboarding_done" => {
            driver
                .wait_for(timeout, "onboarding_done", || async {
                    let ob = driver.observe(ObserveView::Onboarding).await?;
                    Ok((ob["active"] == false).then_some(ob))
                })
                .await?
        }
        "idle" => {
            driver
                .wait_for(timeout, "kernel_idle", || async {
                    let active_work = driver.kernel.active_work_count();
                    let ops = driver
                        .call(services::PLUGIN_REPOS, "operations", Value::Null)
                        .await
                        .unwrap_or_else(|_| json!({ "operations": [] }));
                    let active_ops = ops["operations"].as_array().map_or(0, Vec::len);
                    let is_idle = active_work == 0 && active_ops == 0;
                    Ok(is_idle.then_some(json!({
                        "active_work_count": active_work,
                        "active_plugin_ops": active_ops,
                    })))
                })
                .await?
        }
        other => return Err(format!("unknown wait kind '{other}'")),
    };
    Ok(CommandOutcome::Reply(json!({ "ok": true, "data": data })))
}

fn handle_diagnostics(driver: &AppDriver, val: &Value) -> Result<CommandOutcome, String> {
    let report = driver.diagnostics_report();
    let assert_clean = val["assert_clean"].as_bool().unwrap_or(false);
    if assert_clean && !report.ok {
        return Err(format!(
            "diagnostics check failed: {}",
            report.violations.join("; ")
        ));
    }
    let report_json = serde_json::to_value(report).map_err(|e| format!("encode report: {e}"))?;
    Ok(CommandOutcome::Reply(
        json!({ "ok": true, "report": report_json }),
    ))
}

async fn handle_load_wasm(driver: &AppDriver, val: &Value) -> Result<CommandOutcome, String> {
    let spec = match val["plugin"].as_str().unwrap_or("acp-remote") {
        "acp-remote" => &ACP_REMOTE_WASM,
        "acp-harness-codex" => &ACP_HARNESS_CODEX_WASM,
        "runtime-cloudflare" => &RUNTIME_CLOUDFLARE_WASM,
        other => return Err(format!("unknown wasm plugin '{other}'")),
    };
    let bytes = build_wasm_bytes(spec)?;
    let res = driver.reload_wasm(spec, &bytes).await?;
    Ok(CommandOutcome::Reply(
        json!({ "ok": true, "plugin_id": spec.plugin_id, "result": res }),
    ))
}
