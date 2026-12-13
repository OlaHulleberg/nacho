pub mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::routing::get;
use axum::{Json, Router};
use nacho_contracts::services;
use nacho_contracts::ui::{UiActionReq, UiActionRes};
use nacho_host_local::{
    LocalHttpPlugin, SqliteStoragePlugin, WasmtimeLoader, default_host_dispatch_policy,
    dispatch_ui_action,
};
use nacho_kernel::{Kernel, Payload};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio::time::timeout;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

async fn load_registry() -> Result<Kernel> {
    let wasm = common::build_wasm(
        "plugins/providers",
        "nacho_providers",
        "ui-streaming",
        "release",
        &["--release", "--locked"],
    )?;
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

fn action(action_id: &str, payload: Value) -> UiActionReq {
    UiActionReq {
        surface_id: "picker".into(),
        plugin_id: "nacho.providers".into(),
        service: services::PROVIDERS.into(),
        action_id: action_id.into(),
        payload,
    }
}

async fn register_delayed_source(kernel: &Kernel, entered: Arc<Notify>) -> Result<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let app = Router::new().route(
        "/models",
        get(move || async move {
            entered.notify_one();
            tokio::time::sleep(Duration::from_secs(2)).await;
            Json(json!({"data":[{"id":"remote"}]}))
        }),
    );
    tokio::spawn(async move { axum::serve(listener, app).await });
    let preset = json!({
        "id":"delayed", "label":"Test", "protocol":"test", "default_base_url":base,
        "models":["initial", "chosen"], "key_source":"not_required"
    });
    call(kernel, "register_provider", json!({"preset":preset})).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compiled_registry_serves_selection_and_reads_during_stale_sync() -> Result<()> {
    let kernel = load_registry().await?;
    let entered = Arc::new(Notify::new());
    register_delayed_source(&kernel, entered.clone()).await?;
    let background = kernel.clone();
    let sync = tokio::spawn(async move {
        dispatch_ui_action(&background, &action("sync_stale_models", json!({}))).await
    });
    timeout(Duration::from_secs(5), entered.notified()).await?;
    let duplicate = kernel.clone();
    let queued = tokio::spawn(async move {
        duplicate
            .call_service(services::PROVIDERS, "sync_stale_models", Payload::empty())
            .await
    });
    let selection = json!({"provider_id":"delayed","model":"chosen"});
    let start = Instant::now();
    let selected = call(&kernel, "select_model", selection.clone()).await?;
    assert_eq!(selected["active_model"], "chosen");
    assert!(start.elapsed() < Duration::from_millis(150));
    let start = Instant::now();
    let state = call(&kernel, "get_state", json!({})).await?;
    assert_eq!(state["active_model"], "chosen");
    assert!(start.elapsed() < Duration::from_millis(150));
    let start = Instant::now();
    let response: UiActionRes = dispatch_ui_action(&kernel, &action("select_model", selection))
        .await?
        .parse_json()?;
    assert!(response.ok);
    let elapsed = start.elapsed();
    eprintln!("Selection UI action during sync took {elapsed:?}");
    assert!(elapsed < Duration::from_millis(150));
    assert!(!sync.is_finished());
    let result: UiActionRes = sync.await??.parse_json()?;
    assert!(result.ok);
    assert_eq!(result.data["changed"], true);
    assert_eq!(result.data["active_model"], "chosen");
    let next: Value = queued.await??.parse_json()?;
    assert_eq!(next["changed"], false);
    Ok(())
}
