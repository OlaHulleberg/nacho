use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use nacho_host_local::{WasmtimeLoader, boot_full_kernel, serve, serve_stdio};
use nacho_kernel::{Kernel, Payload};
use serde_json::json;
use tracing_subscriber::EnvFilter;

struct ServeOptions {
    port: u16,
    db: Option<PathBuf>,
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let args: Vec<String> = std::env::args().collect();
    let bin = args
        .first()
        .map(String::as_str)
        .unwrap_or("nacho-host-local");
    let Some(command) = args.get(1) else {
        print_usage(bin);
        std::process::exit(1);
    };

    match command.as_str() {
        "demo" => run_demo_args(&args, bin).await?,
        "serve" => run_serve(&args[2..]).await?,
        "acp" => run_acp(&args[2..]).await?,
        other => {
            eprintln!("Unknown subcommand: {other}");
            std::process::exit(1);
        }
    }

    Ok(())
}

fn print_usage(bin: &str) {
    eprintln!(
        "Usage:\n  {bin} demo <caller.wasm> <greeter_v1.wasm> <greeter_v2.wasm>\n  {bin} serve [--port 7420] [--db path]\n  {bin} acp [--db path]"
    );
}

async fn run_demo_args(args: &[String], bin: &str) -> Result<(), Box<dyn std::error::Error>> {
    if args.len() != 5 {
        eprintln!("Usage: {bin} demo <caller.wasm> <greeter_v1.wasm> <greeter_v2.wasm>");
        std::process::exit(1);
    }
    run_demo(
        PathBuf::from(&args[2]),
        PathBuf::from(&args[3]),
        PathBuf::from(&args[4]),
    )
    .await
}

async fn run_serve(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let options = parse_options(args)?;
    let (kernel, rpc) = boot_full_kernel(options.db.as_deref()).await?;
    let addr = SocketAddr::from(([127, 0, 0, 1], options.port));
    println!("nacho rpc server listening on http://{addr}");
    serve(addr, kernel, rpc).await?;
    Ok(())
}

async fn run_acp(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let options = parse_options(args)?;
    let (kernel, rpc) = boot_full_kernel(options.db.as_deref()).await?;
    serve_stdio(kernel, rpc).await?;
    Ok(())
}

fn parse_options(args: &[String]) -> Result<ServeOptions, Box<dyn std::error::Error>> {
    let mut port = 7420_u16;
    let mut db = None;
    let mut iter = args.iter();
    while let Some(argument) = iter.next() {
        match argument.as_str() {
            "--port" => {
                port = iter
                    .next()
                    .ok_or("--port requires a value")?
                    .parse::<u16>()?;
            }
            "--db" => {
                db = Some(PathBuf::from(iter.next().ok_or("--db requires a value")?));
            }
            other => return Err(format!("unknown option: {other}").into()),
        }
    }
    Ok(ServeOptions { port, db })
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
        .call_service(
            "service.caller",
            "say_hi",
            Payload::json(&json!({"name": "Nacho"}))?,
        )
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
        .call_service(
            "service.caller",
            "say_hi",
            Payload::json(&json!({"name": "Nacho"}))?,
        )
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
