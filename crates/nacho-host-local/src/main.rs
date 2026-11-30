use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;

use nacho_host_local::{boot_full_kernel_with_options, serve_stdio, serve_with_token};
use tracing_subscriber::EnvFilter;

struct ServeOptions {
    host: IpAddr,
    port: u16,
    db: Option<PathBuf>,
    token: Option<String>,
    safe_mode: bool,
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
        "Usage:\n  {bin} serve [--host 127.0.0.1] [--port 7420] [--db path] [--token secret] [--safe-mode]\n  {bin} acp [--db path] [--safe-mode]"
    );
}

async fn run_serve(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let options = parse_options(args)?;
    let (kernel, rpc) =
        boot_full_kernel_with_options(options.db.as_deref(), options.safe_mode).await?;
    let addr = SocketAddr::new(options.host, options.port);
    let token = options.token.or_else(|| {
        std::env::var("NACHO_API_TOKEN")
            .ok()
            .filter(|val| !val.trim().is_empty())
    });
    println!("nacho server listening on http://{addr}");
    serve_with_token(addr, kernel, rpc, token).await?;
    Ok(())
}

async fn run_acp(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let options = parse_options(args)?;
    let (kernel, rpc) =
        boot_full_kernel_with_options(options.db.as_deref(), options.safe_mode).await?;
    serve_stdio(kernel, rpc).await?;
    Ok(())
}

fn parse_options(args: &[String]) -> Result<ServeOptions, Box<dyn std::error::Error>> {
    let mut host = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut port = 7420_u16;
    let mut db = None;
    let mut token = None;
    let mut safe_mode = false;
    let mut iter = args.iter();
    while let Some(argument) = iter.next() {
        match argument.as_str() {
            "--host" => {
                host = iter
                    .next()
                    .ok_or("--host requires a value")?
                    .parse::<IpAddr>()?;
            }
            "--port" => {
                port = iter
                    .next()
                    .ok_or("--port requires a value")?
                    .parse::<u16>()?;
            }
            "--db" => {
                db = Some(PathBuf::from(iter.next().ok_or("--db requires a value")?));
            }
            "--token" => {
                token = Some(iter.next().ok_or("--token requires a value")?.clone());
            }
            "--safe-mode" => safe_mode = true,
            other => return Err(format!("unknown option: {other}").into()),
        }
    }
    Ok(ServeOptions {
        host,
        port,
        db,
        token,
        safe_mode,
    })
}
