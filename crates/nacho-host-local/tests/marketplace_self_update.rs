use std::collections::BTreeMap;
use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::{Path as UrlPath, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::get;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use nacho_contracts::marketplace::{
    InstallReq, InstalledListRes, InstalledRecord, PluginPackage, RegistryIndex, RemoveReq,
    SearchReq, SearchRes, SelfUpdateReq,
};
use nacho_contracts::services;
use nacho_contracts::ui::{UiSlot, UiSnapshot};
use nacho_host_local::{KernelControlPlugin, LocalHttpPlugin, SqliteStoragePlugin, WasmtimeLoader};
use nacho_kernel::{Kernel, KernelError, Payload, PluginState};
use nacho_ui_registry::UiRegistryNativePlugin;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const MARKETPLACE: &str = "nacho.marketplace";
const GREETER: &str = "example.greeter";

struct Builds {
    marketplace_v1: Vec<u8>,
    marketplace_v2: Vec<u8>,
    marketplace_broken: Vec<u8>,
    greeter: Vec<u8>,
}

impl Builds {
    fn compile() -> Result<Self, Box<dyn Error>> {
        Ok(Self {
            marketplace_v1: build_wasm_plugin(
                "marketplace",
                "nacho_marketplace",
                &[],
                "marketplace_v1",
            )?,
            marketplace_v2: build_wasm_plugin(
                "marketplace",
                "nacho_marketplace",
                &["v2"],
                "marketplace_v2",
            )?,
            marketplace_broken: build_wasm_plugin(
                "marketplace",
                "nacho_marketplace",
                &["v2", "fail-mount"],
                "marketplace_broken",
            )?,
            greeter: build_wasm_plugin("example-greeter", "example_greeter", &[], "greeter_e2e")?,
        })
    }
}

struct PackageSpec<'a> {
    id: &'a str,
    version: &'a str,
    description: &'a str,
    base: &'a str,
    artifact: &'a str,
    bytes: &'a [u8],
}

fn package(spec: PackageSpec<'_>) -> PluginPackage {
    PluginPackage {
        id: spec.id.to_owned(),
        version: spec.version.to_owned(),
        description: spec.description.to_owned(),
        sha256: sha256_hex(spec.bytes),
        download_url: format!("{}/artifacts/{}", spec.base, spec.artifact),
        provides: Vec::new(),
        requires: Vec::new(),
    }
}

fn greeter_package<'a>(base: &'a str, bytes: &'a [u8]) -> PluginPackage {
    package(PackageSpec {
        id: GREETER,
        version: "1.0.0",
        description: "Friendly greeting plugin",
        base,
        artifact: "example-greeter",
        bytes,
    })
}

fn build_wasm_plugin(
    plugin_dir: &str,
    artifact_name: &str,
    features: &[&str],
    out_tag: &str,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let root = repo_root()?;
    let manifest = root.join("plugins").join(plugin_dir).join("Cargo.toml");
    let target_dir = root.join("target").join("wasm-test-builds").join(out_tag);

    let mut cmd = Command::new("cargo");
    cmd.arg("build")
        .arg("--manifest-path")
        .arg(&manifest)
        .arg("--target")
        .arg("wasm32-wasip2")
        .arg("--target-dir")
        .arg(&target_dir);
    if !features.is_empty() {
        cmd.args(["--features", &features.join(",")]);
    }

    let output = cmd.output()?;
    if !output.status.success() {
        return Err(format!(
            "failed to build wasm plugin {plugin_dir} ({out_tag}):\n{}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }

    let wasm_path = target_dir
        .join("wasm32-wasip2")
        .join("debug")
        .join(format!("{artifact_name}.wasm"));
    Ok(std::fs::read(&wasm_path)?)
}

fn repo_root() -> Result<PathBuf, Box<dyn Error>> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .ok_or_else(|| "cannot resolve repo root".into())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[derive(Clone)]
struct RegistryState {
    index: Arc<String>,
    artifacts: Arc<BTreeMap<String, Vec<u8>>>,
}

async fn serve_index(State(state): State<RegistryState>) -> impl IntoResponse {
    (
        StatusCode::OK,
        [("content-type", "application/json")],
        state.index.to_string(),
    )
}

async fn serve_artifact(
    State(state): State<RegistryState>,
    UrlPath(name): UrlPath<String>,
) -> impl IntoResponse {
    match state.artifacts.get(&name) {
        Some(bytes) => (StatusCode::OK, STANDARD.encode(bytes)).into_response(),
        None => (StatusCode::NOT_FOUND, String::new()).into_response(),
    }
}

fn registry_router(state: RegistryState) -> Router {
    Router::new()
        .route("/index.json", get(serve_index))
        .route("/artifacts/{name}", get(serve_artifact))
        .with_state(state)
}

fn registry_state(
    packages: Vec<PluginPackage>,
    artifacts: BTreeMap<String, Vec<u8>>,
) -> Result<RegistryState, Box<dyn Error>> {
    let index = serde_json::to_string(&RegistryIndex { packages })?;
    Ok(RegistryState {
        index: Arc::new(index),
        artifacts: Arc::new(artifacts),
    })
}

async fn service_call(
    kernel: &Kernel,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, KernelError> {
    kernel
        .call_service(service, method, Payload::json(&input)?)
        .await?
        .parse_json()
}

async fn marketplace_version(kernel: &Kernel) -> Result<String, Box<dyn Error>> {
    let value = service_call(kernel, services::MARKETPLACE, "version", Value::Null).await?;
    Ok(value["version"].as_str().unwrap_or_default().to_owned())
}

async fn installed(kernel: &Kernel) -> Result<Vec<InstalledRecord>, Box<dyn Error>> {
    let value = service_call(kernel, services::MARKETPLACE, "list_installed", Value::Null).await?;
    let list: InstalledListRes = serde_json::from_value(value)?;
    Ok(list.installed)
}

async fn wait_for_version(kernel: &Kernel, expected: &str) -> Result<(), Box<dyn Error>> {
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        if let Ok(current) = marketplace_version(kernel).await
            && current == expected
        {
            return Ok(());
        }
        if std::time::Instant::now() > deadline {
            return Err(format!("timed out waiting for marketplace version {expected}").into());
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn boot_kernel(marketplace: &[u8]) -> Result<Kernel, Box<dyn Error>> {
    let loader = Arc::new(WasmtimeLoader::new(tokio::runtime::Handle::current())?);
    let kernel = Kernel::with_loader(loader);
    kernel
        .register_plugin(
            Arc::new(SqliteStoragePlugin::in_memory()?),
            Payload::empty(),
        )
        .await?;
    kernel
        .register_plugin(Arc::new(LocalHttpPlugin::new()), Payload::empty())
        .await?;
    kernel
        .register_plugin(
            Arc::new(KernelControlPlugin::new(kernel.clone())),
            Payload::empty(),
        )
        .await?;
    kernel
        .register_plugin(Arc::new(UiRegistryNativePlugin::new()), Payload::empty())
        .await?;
    kernel.load_bytes(marketplace, Payload::empty()).await?;
    let state = kernel
        .status()
        .plugins
        .into_iter()
        .find(|plugin| plugin.id == MARKETPLACE)
        .map(|plugin| plugin.state);
    assert_eq!(state, Some(PluginState::Active));
    Ok(kernel)
}

async fn assert_marketplace_tab(kernel: &Kernel, badge: &str) -> Result<(), Box<dyn Error>> {
    let value = service_call(kernel, services::UI, "get_snapshot", Value::Null).await?;
    let snapshot: UiSnapshot = serde_json::from_value(value)?;
    let surface = snapshot
        .surfaces
        .iter()
        .find(|surface| surface.id == "marketplace.panel")
        .ok_or("marketplace tab is missing from the ui snapshot")?;
    assert_eq!(surface.plugin_id, MARKETPLACE);
    assert_eq!(surface.service, services::MARKETPLACE);
    assert_eq!(
        surface.slot,
        UiSlot::InspectorTab {
            title: "Marketplace".to_owned()
        }
    );
    let text = serde_json::to_string(&surface.root)?;
    assert!(text.contains(badge), "expected {badge} in {text}");
    assert!(text.contains("\"refresh\""), "refresh button missing");
    Ok(())
}

async fn assert_search(kernel: &Kernel, registry_url: &str) -> Result<(), Box<dyn Error>> {
    let request = SearchReq {
        query: "GREETER".to_owned(),
        registry_url: Some(registry_url.to_owned()),
    };
    let value = service_call(kernel, services::MARKETPLACE, "search", json!(request)).await?;
    let found: SearchRes = serde_json::from_value(value)?;
    assert_eq!(found.packages.len(), 1);
    assert_eq!(found.packages[0].id, GREETER);
    assert_eq!(found.packages[0].version, "1.0.0");
    Ok(())
}

async fn assert_checksum_rejected(
    kernel: &Kernel,
    registry_url: &str,
    base: &str,
    bytes: &[u8],
) -> Result<(), Box<dyn Error>> {
    let mut tampered = greeter_package(base, bytes);
    tampered.sha256 = "0".repeat(64);
    let request = InstallReq {
        id: GREETER.to_owned(),
        registry_url: Some(registry_url.to_owned()),
        package: Some(tampered),
    };
    let error = service_call(kernel, services::MARKETPLACE, "install", json!(request)).await;
    match error {
        Err(KernelError::Plugin { code, .. }) => assert_eq!(code, "checksum_mismatch"),
        Err(other) => return Err(format!("unexpected error: {other}").into()),
        Ok(_) => return Err("expected the tampered install to fail".into()),
    }
    assert!(installed(kernel).await?.is_empty());
    Ok(())
}

async fn assert_install(
    kernel: &Kernel,
    registry_url: &str,
    bytes: &[u8],
) -> Result<(), Box<dyn Error>> {
    let request = InstallReq {
        id: GREETER.to_owned(),
        registry_url: Some(registry_url.to_owned()),
        package: None,
    };
    let value = service_call(kernel, services::MARKETPLACE, "install", json!(request)).await?;
    let record: InstalledRecord = serde_json::from_value(value)?;
    assert_eq!(record.id, GREETER);
    assert_eq!(record.sha256, sha256_hex(bytes));
    let greeted = service_call(
        kernel,
        "service.greeter",
        "greet",
        json!({ "name": "Nacho" }),
    )
    .await?;
    assert_eq!(greeted["plugin_version"], "1.0.0");
    let listed = installed(kernel).await?;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, GREETER);
    assert_marketplace_tab(kernel, "v1.0.0").await?;
    Ok(())
}

async fn assert_self_update_rollback(
    kernel: &Kernel,
    base: &str,
    bytes: &[u8],
) -> Result<(), Box<dyn Error>> {
    assert_direct_reload_rolls_back(kernel, bytes).await?;
    let package = package(PackageSpec {
        id: MARKETPLACE,
        version: "2.0.0",
        description: "Broken marketplace build",
        base,
        artifact: "nacho-marketplace-broken",
        bytes,
    });
    let value = service_call(
        kernel,
        services::MARKETPLACE,
        "self_update",
        json!(SelfUpdateReq { package }),
    )
    .await?;
    assert_eq!(value["scheduled"], json!(true));
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(marketplace_version(kernel).await?, "1.0.0");
    assert_marketplace_tab(kernel, "v1.0.0").await?;
    let greeted = service_call(
        kernel,
        "service.greeter",
        "greet",
        json!({ "name": "Nacho" }),
    )
    .await?;
    assert_eq!(greeted["plugin_version"], "1.0.0");
    assert_eq!(installed(kernel).await?.len(), 1);
    Ok(())
}

async fn assert_direct_reload_rolls_back(
    kernel: &Kernel,
    bytes: &[u8],
) -> Result<(), Box<dyn Error>> {
    match kernel.reload_bytes(MARKETPLACE, bytes, None).await {
        Err(KernelError::Plugin { .. }) => {}
        Err(other) => return Err(format!("unexpected error: {other}").into()),
        Ok(()) => return Err("expected the broken marketplace mount to fail".into()),
    }
    assert_eq!(marketplace_version(kernel).await?, "1.0.0");
    Ok(())
}

async fn assert_self_update_hot_swap(
    kernel: &Kernel,
    base: &str,
    bytes: &[u8],
) -> Result<(), Box<dyn Error>> {
    let package = package(PackageSpec {
        id: MARKETPLACE,
        version: "2.0.0",
        description: "Marketplace v2",
        base,
        artifact: "nacho-marketplace-v2",
        bytes,
    });
    let value = service_call(
        kernel,
        services::MARKETPLACE,
        "self_update",
        json!(SelfUpdateReq { package }),
    )
    .await?;
    assert_eq!(value["scheduled"], json!(true));
    assert_eq!(value["target_version"], json!("2.0.0"));
    wait_for_version(kernel, "2.0.0").await?;
    assert_marketplace_tab(kernel, "v2.0.0").await?;
    let listed = installed(kernel).await?;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, GREETER);
    let greeted = service_call(
        kernel,
        "service.greeter",
        "greet",
        json!({ "name": "Nacho" }),
    )
    .await?;
    assert_eq!(greeted["plugin_version"], "1.0.0");
    Ok(())
}

async fn assert_remove(kernel: &Kernel) -> Result<(), Box<dyn Error>> {
    let request = RemoveReq {
        id: GREETER.to_owned(),
    };
    let value = service_call(kernel, services::MARKETPLACE, "remove", json!(request)).await?;
    assert_eq!(value, Value::Null);
    assert!(installed(kernel).await?.is_empty());
    let error = kernel
        .call_service(
            "service.greeter",
            "greet",
            Payload::json(&json!({ "name": "Nacho" }))?,
        )
        .await;
    match error {
        Err(KernelError::ServiceNotFound(_)) => {}
        Err(other) => return Err(format!("unexpected error: {other}").into()),
        Ok(_) => return Err("expected service.greeter to be unloaded".into()),
    }
    assert_marketplace_tab(kernel, "v2.0.0").await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn marketplace_self_update_hot_swap_and_rollback() -> Result<(), Box<dyn Error>> {
    let builds = Builds::compile()?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let registry_url = format!("{base}/index.json");

    let mut artifacts = BTreeMap::new();
    artifacts.insert("example-greeter".to_owned(), builds.greeter.clone());
    artifacts.insert(
        "nacho-marketplace-v2".to_owned(),
        builds.marketplace_v2.clone(),
    );
    artifacts.insert(
        "nacho-marketplace-broken".to_owned(),
        builds.marketplace_broken.clone(),
    );
    let market_package = package(PackageSpec {
        id: MARKETPLACE,
        version: "2.0.0",
        description: "Self-updating marketplace",
        base: &base,
        artifact: "nacho-marketplace-v2",
        bytes: &builds.marketplace_v2,
    });
    let state = registry_state(
        vec![greeter_package(&base, &builds.greeter), market_package],
        artifacts,
    )?;
    tokio::spawn(async move {
        let _ = axum::serve(listener, registry_router(state)).await;
    });

    let kernel = boot_kernel(&builds.marketplace_v1).await?;
    assert_marketplace_tab(&kernel, "v1.0.0").await?;
    assert_search(&kernel, &registry_url).await?;
    assert_checksum_rejected(&kernel, &registry_url, &base, &builds.greeter).await?;
    assert_install(&kernel, &registry_url, &builds.greeter).await?;
    assert_self_update_rollback(&kernel, &base, &builds.marketplace_broken).await?;
    assert_self_update_hot_swap(&kernel, &base, &builds.marketplace_v2).await?;
    assert_remove(&kernel).await?;
    Ok(())
}
