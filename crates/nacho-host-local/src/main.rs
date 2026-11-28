use std::net::SocketAddr;
use std::path::PathBuf;

use nacho_host_local::{boot_full_kernel, serve, serve_stdio};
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
        "serve" => run_serve(&args[2..]).await?,
        "acp" => run_acp(&args[2..]).await?,
        other => {
            eprintln!("Unknown subcommand: {other}");
            print_usage(bin);
            std::process::exit(1);
        }
    }

    Ok(())
}

fn print_usage(bin: &str) {
    eprintln!(
        "Usage:\n  {bin} serve [--port 7420] [--db path]\n  {bin} acp [--db path]"
    );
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
