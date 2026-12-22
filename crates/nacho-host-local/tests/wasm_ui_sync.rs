pub mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::routing::get;
use axum::{Json, Router};
use nacho_contracts::services;
use nacho_host_local::{
    LocalHttpPlugin, SqliteStoragePlugin, WasmtimeLoader, default_host_dispatch_policy,
};
use nacho_kernel::{Kernel, Payload};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio::time::timeout;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

async fn load_registry() -> Result<Kernel> {
    let wasm = common::build_wasm("plugins/providers")?;
    let loader = Arc::new(WasmtimeLoader::new(tokio::runtime::Handle::current())?);
    let kernel = Kernel::with_loader_and_policy(loader, default_host_dispatch_policy());
    kernel
        .register_plugin(
            Arc::new(SqliteStoragePlugin::in_memory()?),
            Payload::empty(),
        )
        .await?;
    kernel
        .register_plugin(Arc::new(LocalHttpPlugin::new()), Payload::empty())
        .await?;
    kernel.load_bytes(&wasm, Payload::empty()).await?;
    Ok(kernel)
}

async fn call(kernel: &Kernel, method: &str, input: Value) -> Result<Value> {
    Ok(kernel
        .call_service(services::PROVIDERS, method, Payload::json(&input)?)
        .await?
        .parse_json()?)
}

async fn register_delayed_source(kernel: &Kernel, entered: Arc<Notify>) -> Result<Arc<Notify>> {
    let release = Arc::new(Notify::new());
    let gate = release.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let app = Router::new().route(
        "/models",
        get(move || async move {
            entered.notify_one();
            gate.notified().await;
            Json(json!({"data":[{"id":"remote"}]}))
        }),
    );
    tokio::spawn(async move { axum::serve(listener, app).await });
    let preset = json!({
        "id":"delayed", "label":"Test", "protocol":"test", "default_base_url":base,
        "models":["initial", "chosen"], "key_source":"not_required"
    });
    call(kernel, "register_provider", json!({"preset":preset})).await?;
    Ok(release)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compiled_registry_serves_selection_and_reads_during_stale_sync() -> Result<()> {
    let kernel = load_registry().await?;
    let entered = Arc::new(Notify::new());
    let release = register_delayed_source(&kernel, entered.clone()).await?;
    let start_sync = || {
        let background = kernel.clone();
        tokio::spawn(async move {
            background
                .call_service(services::PROVIDERS, "sync_stale_models", Payload::empty())
                .await
        })
    };
    let sync = start_sync();
    timeout(Duration::from_secs(5), entered.notified()).await?;
    let queued = start_sync();
    let selection = json!({"provider_id":"delayed","model":"chosen"});
    let start = Instant::now();
    let selected = call(&kernel, "select_model", selection).await?;
    assert_eq!(selected["active_model"], "chosen");
    assert!(start.elapsed() < Duration::from_millis(150));
    let start = Instant::now();
    let state = call(&kernel, "get_state", json!({})).await?;
    assert_eq!(state["active_model"], "chosen");
    assert!(start.elapsed() < Duration::from_millis(150));
    assert!(!sync.is_finished());
    release.notify_one();
    let result: Value = timeout(Duration::from_secs(5), sync).await???.parse_json()?;
    assert_eq!(result["changed"], true);
    assert_eq!(result["active_model"], "chosen");
    let next: Value = timeout(Duration::from_secs(5), queued).await???.parse_json()?;
    assert_eq!(next["changed"], false);
    Ok(())
}
