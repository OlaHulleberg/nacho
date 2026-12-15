#[path = "../tests/full_app_e2e/mod.rs"]
mod harness;
#[path = "nacho_driver/cli.rs"]
mod cli;
#[path = "nacho_driver/commands.rs"]
mod commands;

use std::io::{BufRead, Write};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use cli::{DriverCli, RunMode, parse_args};
use commands::{CommandOutcome, execute_command};
use harness::boundary::{AppImageEnvSim, create_fake_appimage_mount_dir};
use harness::driver::{AppDriver, HermeticConfig};
use harness::mock_cloud::MockCloudServer;
use harness::wasm_plugins::{ACP_HARNESS_CODEX_WASM, ACP_REMOTE_WASM, build_wasm_bytes};
use nacho_contracts::services;
use nacho_host_local::build_router;
use serde_json::json;
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let cfg = match parse_args(&args) {
        Ok(cfg) => cfg,
        Err(msg) => {
            let _ = writeln!(std::io::stderr(), "{msg}");
            return ExitCode::from(2);
        }
    };
    match run(cfg).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            let _ = writeln!(std::io::stderr(), "nacho_driver error: {err}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cfg: DriverCli) -> Result<(), String> {
    let (mut driver, fake_mount) = boot_driver(&cfg).await?;
    let result = run_session(&mut driver, &cfg).await;
    if let Some(dir) = fake_mount {
        let _ = std::fs::remove_dir_all(dir);
    }
    result
}

async fn boot_driver(cfg: &DriverCli) -> Result<(AppDriver, Option<PathBuf>), String> {
    let (driver, fake_mount) = match cfg.mode {
        RunMode::Live => {
            let dir = cfg
                .profile_dir
                .clone()
                .ok_or_else(|| "missing --profile-dir".to_owned())?;
            (AppDriver::start_live(dir).await?, None)
        }
        RunMode::Hermetic => boot_hermetic(cfg).await?,
    };
    if cfg.features.onboard_cloud && cfg.mode == RunMode::Hermetic {
        driver.complete_cloud_onboarding().await?;
        let _ = driver
            .call(services::ACP_REMOTE, "list", json!({ "force": true }))
            .await?;
    }
    if cfg.features.load_wasm {
        let acp_bytes = build_wasm_bytes(&ACP_REMOTE_WASM)?;
        let codex_bytes = build_wasm_bytes(&ACP_HARNESS_CODEX_WASM)?;
        let _ = driver.reload_wasm(&ACP_REMOTE_WASM, &acp_bytes).await?;
        let _ = driver
            .reload_wasm(&ACP_HARNESS_CODEX_WASM, &codex_bytes)
            .await?;
    }
    Ok((driver, fake_mount))
}

async fn boot_hermetic(cfg: &DriverCli) -> Result<(AppDriver, Option<PathBuf>), String> {
    let cloud = Arc::new(MockCloudServer::start().await?);
    cloud.set_pool_delay_ms(cfg.pool_delay_ms);
    cloud.set_turn_chunk_delay_ms(cfg.turn_delay_ms);
    let (appimage_env, fake_mount) = if cfg.appimage_cwd {
        let root = std::env::temp_dir().join(format!(".mount_NachoDriver_{}", std::process::id()));
        let usr = create_fake_appimage_mount_dir(&root)?;
        (
            AppImageEnvSim {
                cwd: Some(usr),
                owd: None,
                appimage: Some("/opt/Nacho.AppImage".to_owned()),
                appdir: Some(root.clone()),
            },
            Some(root),
        )
    } else {
        (AppImageEnvSim::default(), None)
    };
    let driver = AppDriver::start_hermetic(HermeticConfig {
        profile_dir: cfg.profile_dir.clone(),
        cloud: Some(cloud),
        appimage_env,
    })
    .await?;
    Ok((driver, fake_mount))
}

async fn run_session(driver: &mut AppDriver, cfg: &DriverCli) -> Result<(), String> {
    let mode_label = match cfg.mode {
        RunMode::Hermetic => "hermetic",
        RunMode::Live => "live",
    };
    if let Some(addr_str) = &cfg.serve_addr {
        spawn_http_server(driver, addr_str).await?;
    }
    if !cfg.commands.is_empty() {
        for raw in &cfg.commands {
            let outcome = execute_command(driver, mode_label, raw).await?;
            match outcome {
                CommandOutcome::Reply(val) => emit_json(&val),
                CommandOutcome::Quit(val) => {
                    emit_json(&val);
                    return Ok(());
                }
            }
        }
        return Ok(());
    }
    run_stdin_repl(driver, mode_label).await
}

async fn spawn_http_server(driver: &AppDriver, addr_str: &str) -> Result<(), String> {
    let addr: SocketAddr = addr_str
        .parse()
        .map_err(|e| format!("invalid --serve address '{addr_str}': {e}"))?;
    let listener = TcpListener::bind(addr)
        .await
        .map_err(|e| format!("bind {addr}: {e}"))?;
    let bound = listener
        .local_addr()
        .map_err(|e| format!("local_addr: {e}"))?;
    let router = build_router(driver.kernel.clone(), Arc::clone(&driver.rpc));
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    emit_json(&json!({
        "ok": true,
        "serving": format!("http://{bound}"),
        "profile_dir": driver.profile_dir,
    }));
    Ok(())
}

async fn run_stdin_repl(driver: &mut AppDriver, mode_label: &str) -> Result<(), String> {
    let stdin = std::io::stdin();
    for line_res in stdin.lock().lines() {
        let line = line_res.map_err(|e| format!("read stdin: {e}"))?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match execute_command(driver, mode_label, trimmed).await {
            Ok(CommandOutcome::Reply(val)) => emit_json(&val),
            Ok(CommandOutcome::Quit(val)) => {
                emit_json(&val);
                return Ok(());
            }
            Err(err) => emit_json(&json!({ "ok": false, "error": err })),
        }
    }
    Ok(())
}

fn emit_json(val: &serde_json::Value) {
    let _ = writeln!(std::io::stdout(), "{val}");
    let _ = std::io::stdout().flush();
}
