#![cfg(feature = "mobile")]

use nacho_contracts::managed_updates::{ManagedUpdateOutcome, ManagedUpdateRes};
use nacho_contracts::services;
use nacho_host_local::boot_cloud_kernel;
use nacho_kernel::{Payload, PluginState};
use serde_json::json;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cloud_kernel_activates_every_plugin_without_desktop_services()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("cloud-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let db = dir.join("host.sqlite");
    let (kernel, _rpc) = boot_cloud_kernel(&db, &dir.join("files"), &dir.join("cache")).await?;
    assert!(db.is_file());
    assert_mobile_services(kernel.status());
    assert!(!kernel.has_plugin("nacho.runtime.local"));
    assert!(!kernel.has_plugin("nacho.host.workspace-local"));
    let response = kernel
        .call_service(
            "service.update_provider.worker",
            "check",
            Payload::json(&json!({"id":"worker","background":true}))?,
        )
        .await?;
    let check: ManagedUpdateRes = response.parse_json()?;
    assert!(check.ok);
    assert_eq!(check.outcome, ManagedUpdateOutcome::Skipped);
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

fn assert_mobile_services(status: nacho_kernel::KernelStatus) {
    for plugin in &status.plugins {
        assert_eq!(plugin.state, PluginState::Active, "{plugin:?}");
        for required in &plugin.requires {
            assert!(status.active_services.contains(required), "{plugin:?}");
        }
    }
    for service in [
        services::STORAGE,
        services::HTTP,
        services::TIMER,
        services::ENV,
        services::KERNEL_CONTROL,
        services::EXEC,
        services::FILE_STORE,
        services::RPC,
        services::UI,
        services::RUNTIMES,
        "service.runtime.cloudflare",
        services::PLUGIN_REPOS,
        "service.ui.app_updater",
        services::ACP_REMOTE,
        services::LOOP,
    ] {
        assert!(
            status.active_services.iter().any(|s| s == service),
            "{service}"
        );
    }
    for service in [
        services::FS_LOCAL,
        services::SHELL_LOCAL,
        services::GIT_LOCAL,
        services::BROWSER_AUTH,
        services::APP_UPDATE,
        services::SANDBOXES,
        services::VOICE,
        "service.runtime.local",
    ] {
        assert!(
            !status.active_services.iter().any(|s| s == service),
            "{service}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn saved_mobile_profile_renders_before_account_watch_connects()
-> Result<(), Box<dyn std::error::Error>> {
    use nacho_contracts::ui::{UiClientContext, UiFormFactor, UiInput, UiViewport};
    use nacho_host_local::{BootGate, boot_cloud_kernel_with_options, client::UiTransport};
    use std::{sync::Arc, time::Duration};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let dir = std::env::temp_dir().join(format!("paired-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let db = dir.join("host.sqlite");
    let token = format!("ndev_{}", "a".repeat(64));
    seed_profile(&db, &url, &token)?;
    let gate = Arc::new(BootGate::closed());
    let (kernel, _rpc) = boot_cloud_kernel_with_options(
        &db,
        &dir.join("files"),
        &dir.join("cache"),
        None,
        gate.clone(),
    )
    .await?;
    assert_mobile_services(kernel.status());
    assert_saved_identity(&kernel, &token).await?;
    let (tx, mut signals) = tokio::sync::mpsc::unbounded_channel();
    kernel
        .register_plugin(Arc::new(Observer(tx)), Payload::empty())
        .await?;
    let transport = UiTransport::InProcess {
        kernel: kernel.clone(),
    };
    let client = UiClientContext {
        os: "android".into(),
        form_factor: UiFormFactor::Mobile,
        input: UiInput::Touch,
        viewport: UiViewport::Compact,
    };
    let snapshot = transport.get_ui_snapshot_with_context(&client).await?;
    assert!(snapshot.root.is_some());
    assert!(!serde_json::to_string(&snapshot)?.contains("nacho.ui-onboarding.startup"));
    assert!(
        tokio::time::timeout(Duration::from_millis(150), listener.accept())
            .await
            .is_err()
    );
    gate.open();
    let server = tokio::spawn(reject_requests(listener));
    let rejection = tokio::time::timeout(Duration::from_secs(5), signals.recv())
        .await?
        .ok_or("Missing rejection")?;
    assert_eq!(rejection["device_id"], "dev_phone");
    server.abort();
    for plugin in kernel.status().plugins {
        let _ = kernel.unload(&plugin.id).await;
    }
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

fn seed_profile(
    db: &std::path::Path,
    url: &str,
    token: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    drop(nacho_host_local::SqliteStoragePlugin::open(db)?);
    let db = rusqlite::Connection::open(db)?;
    let config = json!({"account":"local","worker_url":url,"deployment_id":"test","device_id":"dev_phone","api_token":token});
    let slot = json!({"id":"nacho.ui-onboarding.startup","plugin_id":"nacho.ui-onboarding","service":"service.ui.onboarding","slot":"startup"});
    for (ns, key, value) in [
        ("runtime_cf", "config", config),
        (
            "ui_state",
            "studio",
            json!({"active_view":"chat","selected_session_id":"saved"}),
        ),
        ("runtime_threads", "saved", json!("cloudflare")),
        (
            "sessions",
            "saved",
            json!({"id":"saved","title":"Saved conversation"}),
        ),
        (
            "session_event_sync",
            "saved",
            json!({"session_id":"saved","head_seq":30}),
        ),
        (
            "ui_shell_slot_providers",
            "nacho.ui-onboarding.startup",
            slot,
        ),
    ] {
        db.execute(
            "INSERT INTO kv VALUES(?1,?2,?3)",
            [ns, key, &value.to_string()],
        )?;
    }
    Ok(())
}

async fn reject_requests(listener: tokio::net::TcpListener) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    while let Ok((mut socket, _)) = listener.accept().await {
        tokio::spawn(async move {
            let mut buffer = [0; 4096];
            let _ = socket.read(&mut buffer).await;
            let _ = socket
                .write_all(
                    b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await;
        });
    }
}

struct Observer(tokio::sync::mpsc::UnboundedSender<serde_json::Value>);

impl nacho_kernel::PluginInstance for Observer {
    fn describe(&self) -> nacho_kernel::Manifest {
        nacho_kernel::Manifest {
            id: "test.observer".into(),
            version: "1".into(),
            requires: vec![],
            provides: vec![],
        }
    }
    fn mount<'a>(
        &'a self,
        ctx: nacho_kernel::Context,
        _: Payload,
    ) -> nacho_kernel::BoxFuture<'a, Result<(), nacho_kernel::KernelError>> {
        Box::pin(async move {
            ctx.subscribe("runtime_cloudflare.device_unauthorized")?;
            Ok(())
        })
    }
    fn on_event<'a>(
        &'a self,
        _: &'a str,
        data: Payload,
    ) -> nacho_kernel::BoxFuture<'a, Result<(), nacho_kernel::KernelError>> {
        Box::pin(async move {
            let _ = self.0.send(data.parse_json()?);
            Ok(())
        })
    }
}

async fn assert_saved_identity(
    kernel: &nacho_kernel::Kernel,
    token: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let identity: serde_json::Value = kernel
        .call_service(
            "service.runtime.cloudflare",
            "device_identity",
            Payload::json(&json!({"api_token":token}))?,
        )
        .await?
        .parse_json()?;
    assert_eq!(identity["device_id"], "dev_phone");
    assert_eq!(identity["enrolled"], true);
    Ok(())
}

mod common;

const RUNTIME: &str = "nacho.runtime.cloudflare";
type TestResult = Result<(), Box<dyn std::error::Error>>;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn paired_upgrade_retires_legacy_runtime_across_restarts() -> TestResult {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use sha2::{Digest, Sha256};

    use std::fmt::Write;

    let bytes = common::build_wasm("crates/nacho-host-local/tests/fixtures/legacy-runtime")?;
    let mut sha256 = String::new();
    for byte in Sha256::digest(&bytes) {
        write!(sha256, "{byte:02x}")?;
    }
    for contracts in [Some("0.1.0"), None] {
        let label = contracts.unwrap_or("legacy");
        let dir = std::env::temp_dir().join(format!("upgrade-{label}-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let db = dir.join("nacho.sqlite");
        let token = format!("ndev_{}", "c".repeat(64));
        seed_profile(&db, "https://phone.invalid", &token)?;
        let mut record = json!({"plugin_id":RUNTIME,"wasm_base64":STANDARD.encode(&bytes),
            "sha256":sha256, "size_bytes":bytes.len()});
        if let Some(version) = contracts {
            record["contracts_version"] = json!(version);
        }
        rusqlite::Connection::open(&db)?.execute(
            "INSERT INTO kv VALUES('kernel_wasm',?1,?2)",
            [RUNTIME, &record.to_string()],
        )?;
        for _ in 0..2 {
            verify_restart(&dir, &token).await?;
            let count: u32 = rusqlite::Connection::open(&db)?.query_row(
                "SELECT count(*) FROM kv WHERE key=?1 AND namespace IN ('kernel_wasm','kernel_wasm_meta','kernel_wasm_quarantine')",
                [RUNTIME], |row| row.get(0))?;
            assert_eq!(count, 0);
        }
        std::fs::remove_dir_all(dir)?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn paired_cloud_boot_recovers_disabled_startup_runtime() -> TestResult {
    let dir = std::env::temp_dir().join(format!("disabled-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let db = dir.join("nacho.sqlite");
    let token = format!("ndev_{}", "d".repeat(64));
    seed_profile(&db, "https://phone.invalid", &token)?;
    rusqlite::Connection::open(&db)?.execute(
        "INSERT INTO kv VALUES('kernel','disabled_plugins',?1)",
        [json!([RUNTIME]).to_string()],
    )?;
    verify_restart(&dir, &token).await?;
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

async fn verify_restart(dir: &std::path::Path, token: &str) -> TestResult {
    use nacho_host_local::{BootGate, boot_cloud_kernel_with_options, client::UiTransport};
    let gate = std::sync::Arc::new(BootGate::closed());
    let (kernel, _rpc) = boot_cloud_kernel_with_options(
        &dir.join("nacho.sqlite"),
        &dir.join("files"),
        &dir.join("cache"),
        None,
        gate,
    )
    .await?;
    assert_mobile_services(kernel.status());
    assert_saved_identity(&kernel, token).await?;
    let transport = UiTransport::InProcess {
        kernel: kernel.clone(),
    };
    assert!(transport.get_ui_snapshot().await?.root.is_some());
    for plugin in kernel.status().plugins {
        let _ = kernel.unload(&plugin.id).await;
    }
    Ok(())
}
