#[cfg(feature = "desktop")]
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
#[cfg(feature = "desktop")]
use std::path::PathBuf;

#[cfg(feature = "desktop")]
use nacho_host_local::{boot_full_kernel_with_options, serve_stdio, serve_with_token};
use nacho_host_local::{init_tracing_default, relay};

#[cfg(feature = "desktop")]
struct ServeOptions {
    host: IpAddr,
    port: u16,
    db: Option<PathBuf>,
    token: Option<String>,
    safe_mode: bool,
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    init_tracing_default();

    let args: Vec<String> = std::env::args().collect();
    if relay::is_headless_invocation(&args[1..]) {
        return relay::run_cli(&args[1..]).await;
    }
    let bin = args
        .first()
        .map(String::as_str)
        .unwrap_or("nacho-host-local");
    let Some(command) = args.get(1) else {
        print_usage(bin);
        std::process::exit(1);
    };

    match command.as_str() {
        "-h" | "--help" => print_usage(bin),
        #[cfg(feature = "desktop")]
        "serve" => run_serve(&args[2..]).await?,
        #[cfg(feature = "desktop")]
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
    println!("Usage:\n  {bin} relay [OPTIONS]\n  {bin} --headless [OPTIONS]");
    #[cfg(feature = "desktop")]
    println!(
        "  {bin} serve [--host 127.0.0.1] [--port 7420] [--db path] [--token secret] [--safe-mode]\n  {bin} acp [--db path] [--safe-mode]"
    );
    println!("Run '{bin} relay --help' for relay options.");
}

#[cfg(feature = "desktop")]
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

#[cfg(feature = "desktop")]
async fn run_acp(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let options = parse_options(args)?;
    let (kernel, rpc) =
        boot_full_kernel_with_options(options.db.as_deref(), options.safe_mode).await?;
    serve_stdio(kernel, rpc).await?;
    Ok(())
}

#[cfg(feature = "desktop")]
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
