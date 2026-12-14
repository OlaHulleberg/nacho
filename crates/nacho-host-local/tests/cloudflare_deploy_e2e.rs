#![cfg(unix)]

mod common;
#[path = "cloudflare/http.rs"]
mod http;
#[path = "cloudflare/plugin_update.rs"]
mod plugin_update;

use std::error::Error;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use axum::{Router, extract::Path as Route, routing::get};
use nacho_contracts::services;
use nacho_host_local::{
    LocalEnvPlugin, LocalHttpPlugin, LocalWorkspacePlugin, SqliteStoragePlugin, WasmtimeLoader,
    default_host_dispatch_policy,
};
use nacho_kernel::{Kernel, Payload, PluginInstance};
use nacho_runtime_cloudflare::RuntimeCloudflareNativePlugin;
use nacho_runtime_registry::RuntimeRegistryNativePlugin;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const SERVICE: &str = "service.runtime.cloudflare";
const FIXTURE: &str = "NACHO_TEST_CF_HOME";

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn executable(path: &Path, body: &str) -> Result<()> {
    fs::write(path, body)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

fn fixture() -> Result<Fixture> {
    let root = std::env::temp_dir().join(format!("nacho-test-cf-{}", getrandom::u64()?));
    fs::create_dir(&root)?;
    let fixture = Fixture(root.clone());
    fs::create_dir_all(root.join(".bun/bin"))?;
    fs::create_dir(root.join("empty"))?;
    executable(&root.join(".bun/bin/cf"), include_str!("cloudflare/cf.py"))?;
    executable(&root.join(".bun/bin/gh"), include_str!("cloudflare/gh.sh"))?;
    Ok(fixture)
}

async fn release_server(root: PathBuf) -> Result<String> {
    let app = Router::new().route(
        "/{asset}",
        get(
            move |Route(asset): Route<String>, headers: axum::http::HeaderMap| async move {
                if asset == "health" {
                    let token = headers["authorization"]
                        .to_str()
                        .unwrap_or_default()
                        .strip_prefix("Bearer ")
                        .unwrap_or_default();
                    assert_eq!(
                        format!("{:x}", Sha256::digest(token.as_bytes())),
                        fs::read_to_string(root.join("worker-secret-hash")).unwrap_or_default()
                    );
                    return (
                        [("content-type", "application/json")],
                        fs::read(root.join("health")).unwrap_or_default(),
                    );
                }
                assert!(!headers.contains_key("authorization"));
                let mime = if asset.ends_with(".gz") {
                    "application/gzip"
                } else {
                    "application/octet-stream"
                };
                let bytes = fs::read(root.join("release").join(asset)).unwrap_or_default();
                ([("content-type", mime)], bytes)
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok(format!("http://{addr}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prebuilt_deploy_from_empty_checkout() -> Result<()> {
    if let Some(root) = std::env::var_os(FIXTURE) {
        return exercise(Path::new(&root)).await;
    }
    for mode in [
        "login", "headless", "invalid", "missing", "tamper", "wasm", "legacy", "plugin",
    ] {
        let Fixture(ref root) = fixture()?;
        if matches!(mode, "wasm" | "plugin") {
            let component = common::build_wasm_plugin(
                "plugins/runtime-cloudflare",
                "nacho_runtime_cloudflare",
                "runtime-cloudflare",
            )?;
            fs::write(root.join("plugin.wasm"), component)?;
        }
        let url = release_server(root.clone()).await?;
        let mut child = tokio::process::Command::new(std::env::current_exe()?);
        child
            .args([
                "--exact",
                "prebuilt_deploy_from_empty_checkout",
                "--nocapture",
            ])
            .current_dir(root.join("empty"))
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", root)
            .env(FIXTURE, root)
            .env("NACHO_CF_WORKER_BUNDLE_URL", url)
            .env("MODE", mode)
            .env(
                "CLOUDFLARE_ACCOUNT_ID",
                if mode == "login" { "a" } else { "b" }.repeat(32),
            );
        if mode == "legacy" {
            child.env_remove("CLOUDFLARE_ACCOUNT_ID");
        }
        if matches!(mode, "headless" | "invalid" | "wasm" | "legacy" | "plugin") {
            child.env("CLOUDFLARE_API_TOKEN", "fixture-token");
        }
        assert!(child.status().await?.success(), "{mode}");
    }
    Ok(())
}

async fn mount(root: &Path) -> Result<Kernel> {
    let loader = Arc::new(WasmtimeLoader::new(tokio::runtime::Handle::current())?);
    let kernel = Kernel::with_loader_and_policy(loader, default_host_dispatch_policy());
    let plugins: Vec<Arc<dyn PluginInstance>> = vec![
        Arc::new(SqliteStoragePlugin::open(root.join("desktop.db"))?),
        Arc::new(LocalWorkspacePlugin::new()),
        Arc::new(LocalEnvPlugin::new()),
        Arc::new(http::FixtureHttp(
            LocalHttpPlugin::new(),
            std::env::var("NACHO_CF_WORKER_BUNDLE_URL")?,
        )),
        Arc::new(RuntimeRegistryNativePlugin::new()),
    ];
    for plugin in plugins {
        kernel.register_plugin(plugin, Payload::empty()).await?;
    }
    if root.join("plugin.wasm").exists() {
        kernel
            .load_bytes(&fs::read(root.join("plugin.wasm"))?, Payload::empty())
            .await?;
    } else {
        kernel
            .register_plugin(
                Arc::new(RuntimeCloudflareNativePlugin::new()),
                Payload::empty(),
            )
            .await?;
    }
    Ok(kernel)
}

async fn action(kernel: &Kernel, method: &str) -> Result<Value> {
    let response = kernel
        .call_service(SERVICE, method, Payload::json(&json!({}))?)
        .await?;
    let value = response.parse_json::<Value>()?;
    assert!(!value.to_string().contains("sensitive-output"));
    Ok(value)
}

async fn stored(kernel: &Kernel, key: &str) -> Result<Value> {
    let request = Payload::json(&json!({"namespace":"runtime_cf", "key":key}))?;
    let response = kernel
        .call_service(services::STORAGE, "kv_get", request)
        .await?;
    Ok(response.parse_json::<Value>()?["value"].take())
}

fn release(root: &Path, variant: &str, scenario: &str) -> Result<()> {
    let status = Command::new("python3")
        .current_dir(root)
        .args([
            "-c",
            include_str!("cloudflare/release.py"),
            variant,
            scenario,
        ])
        .status()?;
    assert!(status.success());
    fs::write(root.join("scenario"), scenario)?;
    Ok(())
}

fn check_cleanup(root: &Path) -> Result<()> {
    for dir in fs::read_to_string(root.join("stages"))?.lines() {
        assert!(!Path::new(dir).exists());
    }
    assert!(fs::read_dir(root.join("empty"))?.next().is_none());
    Ok(())
}

async fn exercise(root: &Path) -> Result<()> {
    let mode = std::env::var("MODE")?;
    if mode == "plugin" {
        return plugin_update::exercise(root).await;
    }
    let kernel = mount(root).await?;
    fs::write(root.join("scenario"), &mode)?;
    if matches!(mode.as_str(), "invalid" | "missing") {
        return verify_auth_error(&kernel, root, &mode).await;
    }
    let variant = if mode == "login" { "isolate" } else { "r2" };
    if mode == "tamper" {
        return verify_failure_paths(&kernel, root).await;
    }
    release(root, variant, "success")?;
    if mode == "legacy" {
        return verify_legacy_account(&kernel, root).await;
    }
    let original = provision(&kernel, root).await?;
    if mode == "login" {
        rotate_login(root)?;
    }
    verify_upgrade(root, &kernel, &mode, variant, &original).await?;
    if mode == "headless" {
        return verify_negotiation(root, kernel).await;
    }
    if mode == "login" {
        verify_revocation(&kernel, root).await?;
    }
    check_cleanup(root)
}

async fn verify_legacy_account(kernel: &Kernel, root: &Path) -> Result<()> {
    assert_eq!(action(kernel, "confirm_deploy").await?["ok"], true);
    let mut legacy = stored(kernel, "config").await?;
    legacy
        .as_object_mut()
        .ok_or("missing config")?
        .remove("account_id");
    kernel
        .call_service(
            services::STORAGE,
            "kv_put",
            Payload::json(&json!({
                "namespace":"runtime_cf","key":"config","value":legacy
            }))?,
        )
        .await?;
    fs::write(root.join("scenario"), "ambiguous")?;
    let result = action(kernel, "check_worker").await?;
    assert_eq!(result["ok"], false, "{result}");
    assert!(
        result["message"]
            .as_str()
            .is_some_and(|s| s.contains("Set CLOUDFLARE_ACCOUNT_ID"))
    );
    assert!(stored(kernel, "config").await?["account_id"].is_null());
    fs::write(root.join("scenario"), "single")?;
    let result = action(kernel, "check_worker").await?;
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(
        stored(kernel, "config").await?["account_id"],
        "b".repeat(32)
    );
    assert_eq!(deploys(root)?, 1);
    check_cleanup(root)
}

async fn managed(kernel: &Kernel, method: &str) -> Result<Value> {
    let req = Payload::json(&json!({"id":"worker"}))?;
    let result = kernel
        .call_service("service.update_provider.worker", method, req)
        .await?;
    Ok(result.parse_json()?)
}

async fn apply_managed_release(kernel: &Kernel, root: &Path) -> Result<()> {
    let offer = managed(kernel, "check").await?;
    assert_eq!(offer["data"]["available"]["sequence"], 2, "{offer}");
    assert_eq!(deploys(root)?, 1);
    let items = managed(kernel, "list").await?;
    assert_eq!(items[0]["auto_update"], true);
    assert_eq!(items[0]["can_apply"], true);
    assert_eq!(items[0]["latest_build_id"], offer["data"]["available"]["build_id"]);
    assert_eq!(managed(kernel, "apply").await?["ok"], true);
    assert_eq!(deploys(root)?, 2);
    wait_for_update(kernel, "succeeded").await?;
    assert_eq!(managed(kernel, "list").await?[0]["status"], "current");
    Ok(())
}

async fn verify_upgrade(
    root: &Path,
    kernel: &Kernel,
    mode: &str,
    variant: &str,
    original: &Value,
) -> Result<()> {
    release(root, variant, "upgrade")?;
    apply_managed_release(kernel, root).await?;
    let upgraded = stored(kernel, "config").await?;
    assert_eq!(upgraded["api_token"], original["api_token"]);
    assert_eq!(upgraded["observed"]["release"]["sequence"], 2);
    assert_eq!(upgraded["worker_api"], original["worker_api"]);
    verify_commands(root, mode, original)?;
    update(kernel, "idle").await?;
    assert_eq!(deploys(root)?, 2);
    Ok(())
}

fn rotate_login(root: &Path) -> Result<()> {
    assert!(
        !fs::read(root.join("default.enc"))?
            .windows(5)
            .any(|w| w == b"first")
    );
    let status = Command::new("bash").current_dir(root)
        .args(["-c", "printf rotated | openssl enc -aes-256-cbc -pbkdf2 -pass pass:test-keychain -out default.enc"])
        .status()?;
    assert!(status.success());
    Ok(())
}

fn deploys(root: &Path) -> Result<usize> {
    Ok(fs::read_to_string(root.join("log"))?
        .matches("deploy --prebuilt")
        .count())
}

async fn restart_legacy(root: &Path, kernel: Kernel) -> Result<Kernel> {
    let mut legacy = stored(&kernel, "config").await?;
    let saved = legacy.as_object_mut().ok_or("missing desktop config")?;
    for field in ["observed", "channel", "available"] {
        saved.remove(field);
    }
    kernel
        .call_service(
            services::STORAGE,
            "kv_put",
            Payload::json(&json!({
                "namespace": "runtime_cf", "key": "config", "value": legacy
            }))?,
        )
        .await?;
    drop(kernel);
    let kernel = mount(root).await?;
    for _ in 0..500 {
        if stored(&kernel, "config").await?["observed"]["observed_at_ms"].is_i64() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Ok(kernel)
}

async fn verify_negotiation(root: &Path, kernel: Kernel) -> Result<()> {
    let account = std::env::var("CLOUDFLARE_ACCOUNT_ID")?;
    let key = format!("deployment:{account}");
    let verified = stored(&kernel, &key).await?;
    assert_eq!(verified["previous"]["release"]["sequence"], 1);
    assert_eq!(verified["outcome"], "verified");
    assert_eq!(
        verified["observed"]["release"],
        verified["target"]["release"]
    );
    let kernel = restart_legacy(root, kernel).await?;
    let current = stored(&kernel, "config").await?;
    assert_eq!(current["observed"]["release"]["sequence"], 2);
    assert_eq!(deploys(root)?, 2);
    let failed = verify_failed_update(root, &kernel, &key, &verified, &current).await?;
    verify_rejections(root, &kernel, &account, failed).await?;
    verify_mismatch(root, &kernel, &key, &current).await?;
    check_cleanup(root)
}

async fn verify_failed_update(
    root: &Path,
    kernel: &Kernel,
    key: &str,
    verified: &Value,
    current: &Value,
) -> Result<Value> {
    release(root, "r2", "failed-update")?;
    update(kernel, "failed").await?;
    let failed = stored(kernel, key).await?;
    assert_eq!(failed["outcome"], "deploy_failed");
    assert_eq!(failed["previous"]["release"]["sequence"], 2);
    assert_eq!(failed["target"]["release"]["sequence"], 3);
    assert_eq!(
        failed["previous"]["manifest_digest"],
        verified["target"]["manifest_digest"]
    );
    assert!(failed["previous"]["manifest_digest"].is_string());
    assert_eq!(failed["observed"]["release"], failed["previous"]["release"]);
    assert!(failed["timestamp_ms"].is_i64());
    assert!(
        !failed
            .to_string()
            .contains(current["api_token"].as_str().ok_or("missing token")?)
    );
    update(kernel, "failed").await?;
    Ok(failed)
}

async fn verify_rejections(
    root: &Path,
    kernel: &Kernel,
    account: &str,
    failed: Value,
) -> Result<()> {
    let key = format!("deployment:{account}");
    for (scenario, outcome) in [("success", "stale"), ("incompatible", "incompatible")] {
        release(root, "r2", scenario)?;
        update(kernel, "failed").await?;
        assert_eq!(
            stored(kernel, &format!("rejected:{account}")).await?["outcome"],
            outcome
        );
        assert_eq!(stored(kernel, &key).await?, failed);
    }
    assert_eq!(deploys(root)?, 3);
    Ok(())
}

async fn verify_mismatch(root: &Path, kernel: &Kernel, key: &str, current: &Value) -> Result<()> {
    release(root, "r2", "wrong-build")?;
    update(kernel, "failed").await?;
    update(kernel, "failed").await?;
    assert_eq!(stored(kernel, key).await?["outcome"], "health_mismatch");
    assert_eq!(deploys(root)?, 4);
    assert_eq!(stored(kernel, "config").await?, *current);
    let receipt = stored(kernel, key).await?;
    let live = json!({"ok":true, "worker_api":5, "release":receipt["target"]["release"]});
    fs::write(root.join("health"), serde_json::to_vec(&live)?)?;
    update(kernel, "idle").await?;
    assert_eq!(stored(kernel, key).await?["outcome"], "verified");
    assert_eq!(deploys(root)?, 4);
    Ok(())
}

async fn update(kernel: &Kernel, phase: &str) -> Result<()> {
    let result = action(kernel, "update_worker").await?;
    assert_eq!(result["ok"], true, "{result}");
    wait_for_update(kernel, phase).await
}

async fn wait_for_update(kernel: &Kernel, phase: &str) -> Result<()> {
    for _ in 0..500 {
        let state = stored(kernel, "update_ui").await?;
        if state["phase"] != "updating" {
            let actual = state["phase"].as_str().unwrap_or("idle");
            assert_eq!(actual, phase, "{state}");
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Err("update did not complete".into())
}

async fn verify_failure_paths(kernel: &Kernel, root: &Path) -> Result<()> {
    for (scenario, expected) in [
        ("bad-signature", "signature"),
        ("bad-index", "SHA-256"),
        ("bad-archive", "SHA-256"),
        ("bad-file", "SHA-256"),
        ("extra-entry", "archive"),
        ("deploy-error", "deployment failed"),
    ] {
        release(root, "isolate", scenario)?;
        let result = action(kernel, "confirm_deploy").await?;
        assert_eq!(result["ok"], false);
        assert!(
            result["message"]
                .as_str()
                .is_some_and(|s| s.contains(expected)),
            "{result}"
        );
        if scenario != "deploy-error" {
            assert!(!fs::read_to_string(root.join("log"))?.contains("deploy"));
        }
        assert!(stored(kernel, "config").await?.is_null());
        check_cleanup(root)?;
    }
    Ok(())
}

async fn verify_revocation(kernel: &Kernel, root: &Path) -> Result<()> {
    let before = fs::read_to_string(root.join("log"))?;
    let original = stored(kernel, "config").await?;
    for (scenario, expected) in [
        ("mismatch", "account mismatch"),
        ("revoked", "sign-in failed"),
    ] {
        fs::write(root.join("scenario"), scenario)?;
        let result = action(kernel, "sign_in").await?;
        assert_eq!(result["ok"], false);
        assert!(
            result["message"]
                .as_str()
                .is_some_and(|s| s.contains(expected)),
            "{result}"
        );
        assert_eq!(stored(kernel, "config").await?, original);
    }
    let after = fs::read_to_string(root.join("log"))?;
    assert_eq!(
        before.matches("deploy").count(),
        after.matches("deploy").count()
    );
    assert_eq!(after.matches("auth login").count(), 2);
    Ok(())
}

async fn verify_auth_error(kernel: &Kernel, root: &Path, mode: &str) -> Result<()> {
    if mode == "missing" {
        executable(
            &root.join(".bun/bin/cf"),
            "#!/bin/bash\nexec /nonexistent/cf\n",
        )?;
    }
    let result = action(kernel, "sign_in").await?;
    assert_eq!(result["ok"], false);
    let message = if mode == "missing" {
        "CLI not found"
    } else {
        "CLOUDFLARE_API_TOKEN"
    };
    assert!(
        result["message"]
            .as_str()
            .is_some_and(|s| s.contains(message)),
        "{result}"
    );
    assert!(stored(kernel, "config").await?.is_null());
    Ok(())
}

async fn provision(kernel: &Kernel, root: &Path) -> Result<Value> {
    let result = action(kernel, "confirm_deploy").await?;
    assert_eq!(result["ok"], true, "{result}");
    let original = stored(kernel, "config").await?;
    assert_eq!(
        original["account_id"],
        std::env::var("CLOUDFLARE_ACCOUNT_ID")?
    );
    let token = original["api_token"].as_str().ok_or("missing secret")?;
    assert_eq!(
        fs::read_to_string(root.join("worker-secret-hash"))?,
        format!("{:x}", Sha256::digest(token.as_bytes()))
    );
    Ok(original)
}

fn verify_commands(root: &Path, mode: &str, original: &Value) -> Result<()> {
    let log = fs::read_to_string(root.join("log"))?;
    assert_eq!(
        log.matches("auth login").count(),
        usize::from(mode == "login")
    );
    assert_eq!(log.matches("--secrets-file").count(), 1);
    assert!(log.ends_with("deploy --prebuilt\n"));
    assert!(!log.contains(original["api_token"].as_str().ok_or("missing secret")?));
    Ok(())
}
