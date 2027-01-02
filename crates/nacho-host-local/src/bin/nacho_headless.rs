use nacho_host_local::relay::RelayClient;
use std::{env, path::PathBuf};

const USAGE: &str =
    "Usage: nacho-headless relay --url URL --token TOKEN [--device-id ID] [--db PATH]
Environment: NACHO_SERVER_URL, NACHO_DEVICE_TOKEN, NACHO_DEVICE_ID, NACHO_DB";

struct Options {
    url: String,
    token: String,
    device_id: String,
    db: Option<PathBuf>,
}

fn options() -> Result<Option<Options>, String> {
    let mut args = env::args().skip(1);
    match args.next().as_deref() {
        Some("relay") => {}
        Some("-h" | "--help") => return Ok(None),
        _ => return Err(USAGE.into()),
    }
    let mut opts = Options {
        url: env::var("NACHO_SERVER_URL").unwrap_or_default(),
        token: env::var("NACHO_DEVICE_TOKEN").unwrap_or_default(),
        device_id: env::var("NACHO_DEVICE_ID").unwrap_or_else(|_| "default".into()),
        db: env::var_os("NACHO_DB").map(PathBuf::from),
    };
    while let Some(flag) = args.next() {
        if matches!(flag.as_str(), "-h" | "--help") {
            return Ok(None);
        }
        let value = args
            .next()
            .filter(|v| !v.starts_with("--"))
            .ok_or_else(|| USAGE.to_owned())?;
        match flag.as_str() {
            "--url" => opts.url = value,
            "--token" => opts.token = value,
            "--device-id" => opts.device_id = value,
            "--db" => opts.db = Some(value.into()),
            _ => return Err(USAGE.into()),
        }
    }
    if opts.url.is_empty() || opts.token.is_empty() {
        return Err(USAGE.into());
    }
    Ok(Some(opts))
}

#[cfg(unix)]
async fn shutdown() -> std::io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate())?;
    tokio::select! {
        result = tokio::signal::ctrl_c() => result,
        _ = term.recv() => Ok(()),
    }
}

#[cfg(not(unix))]
async fn shutdown() -> std::io::Result<()> {
    tokio::signal::ctrl_c().await
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let Some(opts) = options()? else {
        println!("{USAGE}");
        return Ok(());
    };
    tracing_subscriber::fmt().with_env_filter("warn").init();
    let relay = RelayClient::new(&opts.url, &opts.token, opts.device_id)?;
    relay.run(opts.db.as_deref(), shutdown()).await?;
    Ok(())
}
