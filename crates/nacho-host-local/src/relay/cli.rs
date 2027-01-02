use std::env;
use std::path::PathBuf;

use serde::Deserialize;

use super::RelayClient;

const USAGE: &str = "Usage: nacho (relay | --headless) [--url URL] [--token TOKEN] [--device-id ID] [--db PATH] [--config PATH]
Set NACHO_HEADLESS=1 or true to omit the subcommand.
Options override NACHO_SERVER_URL, NACHO_DEVICE_TOKEN, NACHO_DEVICE_ID and NACHO_DB.
JSON defaults: $XDG_CONFIG_HOME/nacho/relay.json or $HOME/.config/nacho/relay.json
Fields: url and token (required from any source), device_id (default: default), db";

#[derive(Default, Deserialize)]
struct Config {
    url: Option<String>,
    token: Option<String>,
    device_id: Option<String>,
    db: Option<PathBuf>,
}

fn explicit_mode(args: &[String]) -> bool {
    matches!(
        args.first().map(String::as_str),
        Some("relay" | "--headless")
    )
}

fn headless(args: &[String], setting: Option<&str>) -> bool {
    explicit_mode(args)
        || (matches!(setting, Some("1" | "true"))
            && !matches!(args.first().map(String::as_str), Some("serve" | "acp")))
}

pub fn is_headless_invocation(args: &[String]) -> bool {
    headless(args, env::var("NACHO_HEADLESS").ok().as_deref())
}

fn flags(args: &[String]) -> Result<(Config, Option<PathBuf>), String> {
    let mut options = Config::default();
    let mut path = None;
    let mut iter = args.iter().skip(usize::from(explicit_mode(args)));
    while let Some(flag) = iter.next() {
        let value = iter
            .next()
            .filter(|v| !v.starts_with("--"))
            .ok_or_else(|| format!("{flag} requires a value\n{USAGE}"))?;
        match flag.as_str() {
            "--url" => options.url = Some(value.clone()),
            "--token" => options.token = Some(value.clone()),
            "--device-id" => options.device_id = Some(value.clone()),
            "--db" => options.db = Some(value.into()),
            "--config" => path = Some(value.into()),
            _ => return Err(format!("Unknown relay option: {flag}\n{USAGE}")),
        }
    }
    Ok((options, path))
}

fn default_path() -> Option<PathBuf> {
    let directory = |key| {
        env::var_os(key)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let root = directory("XDG_CONFIG_HOME")
        .or_else(|| directory("HOME").map(|home| home.join(".config")))?;
    Some(root.join("nacho/relay.json"))
}

fn read_config(explicit: Option<PathBuf>) -> Result<Config, String> {
    let optional = explicit.is_none();
    let Some(path) = explicit.or_else(default_path) else {
        return Ok(Config::default());
    };
    let data = match std::fs::read(&path) {
        Ok(data) => data,
        Err(error) if optional && error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Config::default());
        }
        Err(error) => return Err(format!("Cannot read {}: {error}", path.display())),
    };
    serde_json::from_slice(&data).map_err(|error| format!("Invalid {}: {error}", path.display()))
}

struct Options {
    url: String,
    token: String,
    device_id: String,
    db: Option<PathBuf>,
}

fn resolve(
    flags: Config,
    file: Config,
    var: impl Fn(&str) -> Option<String>,
) -> Result<Options, String> {
    let url = flags
        .url
        .or_else(|| var("NACHO_SERVER_URL"))
        .or(file.url)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("Missing relay URL\n{USAGE}"))?;
    let token = flags
        .token
        .or_else(|| var("NACHO_DEVICE_TOKEN"))
        .or(file.token)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("Missing device token\n{USAGE}"))?;
    let device_id = flags
        .device_id
        .or_else(|| var("NACHO_DEVICE_ID"))
        .or(file.device_id)
        .unwrap_or_else(|| "default".into());
    let db = flags
        .db
        .or_else(|| var("NACHO_DB").map(PathBuf::from))
        .or(file.db);
    Ok(Options {
        url,
        token,
        device_id,
        db,
    })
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

pub async fn run_cli(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    if args
        .iter()
        .any(|arg| matches!(arg.as_str(), "-h" | "--help"))
    {
        println!("{USAGE}");
        return Ok(());
    }
    let (flags, path) = flags(args)?;
    let opts = resolve(flags, read_config(path)?, |key| env::var(key).ok())?;
    let relay = RelayClient::new(&opts.url, &opts.token, opts.device_id)?;
    relay.run(opts.db.as_deref(), shutdown()).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(line: &str) -> Vec<String> {
        line.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn invocation_modes() {
        assert!(is_headless_invocation(&args("relay")));
        assert!(is_headless_invocation(&args("--headless")));
        assert!(!headless(&[], None));
        assert!(!headless(&[], Some("0")));
        assert!(headless(&[], Some("1")));
        assert!(headless(&args("--db local"), Some("true")));
        assert!(!headless(&args("serve"), Some("true")));
        assert!(!headless(&args("acp"), Some("1")));
    }

    #[test]
    fn precedence_is_per_field() {
        let (flags, path) = flags(&args("relay --url cli --db local --config test.json")).unwrap();
        assert_eq!(path, Some(PathBuf::from("test.json")));
        let file =
            serde_json::from_str(r#"{"url":"file","token":"file","device_id":"pi","db":"file"}"#)
                .unwrap();
        let opts = resolve(flags, file, |key| match key {
            "NACHO_SERVER_URL" | "NACHO_DEVICE_TOKEN" | "NACHO_DB" => Some("env".into()),
            _ => None,
        })
        .unwrap();
        assert_eq!(opts.url, "cli");
        assert_eq!(opts.token, "env");
        assert_eq!(opts.device_id, "pi");
        assert_eq!(opts.db, Some(PathBuf::from("local")));
    }

    #[test]
    fn defaults_and_required_fields() {
        let file = serde_json::from_str(r#"{"url":"server","token":"secret"}"#).unwrap();
        let opts = resolve(Config::default(), file, |_| None).unwrap();
        assert_eq!(opts.device_id, "default");
        assert_eq!(opts.db, None);
        assert!(resolve(Config::default(), Config::default(), |_| None).is_err());
    }

    #[tokio::test]
    async fn explicit_config_errors() {
        let missing = run_cli(&args("relay --config missing-relay.json"))
            .await
            .unwrap_err();
        assert!(
            missing
                .to_string()
                .contains("Cannot read missing-relay.json")
        );
        let invalid = run_cli(&args("--headless --config Cargo.toml"))
            .await
            .unwrap_err();
        assert!(invalid.to_string().contains("Invalid Cargo.toml"));
    }

    #[tokio::test]
    async fn help_skips_configuration() {
        run_cli(&args("relay --help --config missing-relay.json"))
            .await
            .unwrap();
        run_cli(&args("--headless -h")).await.unwrap();
    }
}
