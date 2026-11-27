use std::path::PathBuf;
use std::sync::Arc;

use nacho_host_local::WasmtimeLoader;
use nacho_kernel::{Kernel, Payload};
use serde_json::json;
use tracing_subscriber::EnvFilter;

#[tokio::main(flavor = "multi_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!(
            "Usage:\n  {} demo <caller.wasm> <greeter_v1.wasm> <greeter_v2.wasm>",
            args[0]
        );
        std::process::exit(1);
    }

    match args[1].as_str() {
        "demo" => {
            if args.len() != 5 {
                eprintln!(
                    "Usage: {} demo <caller.wasm> <greeter_v1.wasm> <greeter_v2.wasm>",
                    args[0]
                );
                std::process::exit(1);
            }
            run_demo(
                PathBuf::from(&args[2]),
                PathBuf::from(&args[3]),
                PathBuf::from(&args[4]),
            )
            .await?;
        }
        other => {
            eprintln!("Unknown subcommand: {other}");
            std::process::exit(1);
        }
    }

    Ok(())
}

async fn run_demo(
    caller_path: PathBuf,
    greeter_v1_path: PathBuf,
    greeter_v2_path: PathBuf,
) -> Result<(), Box<dyn std::error::Error>> {
    let loader = Arc::new(WasmtimeLoader::new(tokio::runtime::Handle::current())?);
    let kernel = Kernel::with_loader(loader);

    let caller_bytes = std::fs::read(&caller_path)?;
    let greeter_v1 = std::fs::read(&greeter_v1_path)?;
    let greeter_v2 = std::fs::read(&greeter_v2_path)?;

    println!("1) Loading example.caller FIRST (requires service.greeter)...");
    kernel.load_bytes(&caller_bytes, Payload::empty()).await?;
    println!("   Status: {:?}\n", kernel.status().plugins);

    println!("2) Loading example.greeter v1...");
    kernel.load_bytes(&greeter_v1, Payload::empty()).await?;
    println!("   Active services: {:?}", kernel.status().active_services);

    let res_v1: serde_json::Value = kernel
        .call_service("service.caller", "say_hi", Payload::json(&json!({"name": "Nacho"}))?)
        .await?
        .parse_json()?;
    let pipe_v1: String = kernel
        .emit("demo.transform", Payload::json(&"ping")?)
        .await?
        .parse_json()?;
    println!("   service.caller -> {res_v1}");
    println!("   demo.transform -> {pipe_v1}\n");

    println!("3) Live hot-swapping example.greeter v1 -> v2 (zero restart)...");
    kernel
        .reload_bytes("example.greeter", &greeter_v2, None)
        .await?;

    let res_v2: serde_json::Value = kernel
        .call_service("service.caller", "say_hi", Payload::json(&json!({"name": "Nacho"}))?)
        .await?
        .parse_json()?;
    let pipe_v2: String = kernel
        .emit("demo.transform", Payload::json(&"ping")?)
        .await?
        .parse_json()?;
    println!("   service.caller -> {res_v2}");
    println!("   demo.transform -> {pipe_v2}\n");

    println!("4) Unloading example.greeter -> verifying Cordis zero-leak teardown...");
    kernel.unload("example.greeter").await?;
    let final_status = kernel.status();
    println!("   Status: {final_status:#?}");
    assert_eq!(final_status.active_services.len(), 0);
    assert_eq!(final_status.active_subscriptions, 0);
    assert_eq!(final_status.active_interceptors, 0);
    assert_eq!(final_status.active_scopes, 0);
    assert_eq!(final_status.active_handles, 0);
    println!("\nAll Cordis + WASM hot-swap invariants verified cleanly!");
    Ok(())
}
