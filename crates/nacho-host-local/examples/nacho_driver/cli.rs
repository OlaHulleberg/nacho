use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunMode {
    Hermetic,
    Live,
}

#[derive(Debug, Clone, Default)]
pub struct BootFeatures {
    pub onboard_cloud: bool,
    pub load_wasm: bool,
}

#[derive(Debug, Clone)]
pub struct DriverCli {
    pub mode: RunMode,
    pub profile_dir: Option<PathBuf>,
    pub pool_delay_ms: u64,
    pub turn_delay_ms: u64,
    pub appimage_cwd: bool,
    pub features: BootFeatures,
    pub serve_addr: Option<String>,
    pub commands: Vec<String>,
}

impl Default for DriverCli {
    fn default() -> Self {
        Self {
            mode: RunMode::Hermetic,
            profile_dir: None,
            pool_delay_ms: 0,
            turn_delay_ms: 40,
            appimage_cwd: false,
            features: BootFeatures::default(),
            serve_addr: None,
            commands: Vec::new(),
        }
    }
}

pub fn parse_args(args: &[String]) -> Result<DriverCli, String> {
    let mut cli = DriverCli::default();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--help" | "-h" => return Err(usage_text()),
            "--mode" => {
                let val = next_arg(args, &mut i, "--mode")?;
                cli.mode = match val.as_str() {
                    "hermetic" => RunMode::Hermetic,
                    "live" => RunMode::Live,
                    other => return Err(format!("unknown --mode '{other}' (expected hermetic|live)")),
                };
            }
            "--profile-dir" => {
                cli.profile_dir = Some(PathBuf::from(next_arg(args, &mut i, "--profile-dir")?));
            }
            "--pool-delay-ms" => {
                cli.pool_delay_ms = parse_u64(args, &mut i, "--pool-delay-ms")?;
            }
            "--turn-delay-ms" => {
                cli.turn_delay_ms = parse_u64(args, &mut i, "--turn-delay-ms")?;
            }
            "--onboard-cloud" => cli.features.onboard_cloud = true,
            "--appimage-cwd" => cli.appimage_cwd = true,
            "--wasm" => cli.features.load_wasm = true,
            "--serve" => cli.serve_addr = Some(next_arg(args, &mut i, "--serve")?),
            "--cmd" => cli.commands.push(next_arg(args, &mut i, "--cmd")?),
            other => return Err(format!("unknown argument '{other}'\n\n{}", usage_text())),
        }
        i += 1;
    }
    if cli.mode == RunMode::Live && cli.profile_dir.is_none() {
        return Err("--mode live requires --profile-dir <dir> (isolated from ~/.local/share/nacho)".to_owned());
    }
    Ok(cli)
}

fn next_arg(args: &[String], idx: &mut usize, flag: &str) -> Result<String, String> {
    *idx += 1;
    args.get(*idx)
        .cloned()
        .ok_or_else(|| format!("missing value for {flag}"))
}

fn parse_u64(args: &[String], idx: &mut usize, flag: &str) -> Result<u64, String> {
    let raw = next_arg(args, idx, flag)?;
    raw.parse::<u64>()
        .map_err(|e| format!("invalid integer for {flag} ('{raw}'): {e}"))
}

fn usage_text() -> String {
    [
        "Usage: nacho_driver [OPTIONS]",
        "  --mode hermetic|live     Runtime mode (default: hermetic)",
        "  --profile-dir <dir>      Profile directory (required in live mode; never ~/.local/share/nacho)",
        "  --onboard-cloud          Run cloud onboarding immediately after boot (hermetic)",
        "  --pool-delay-ms <ms>     Mock pool_operation latency in ms (hermetic)",
        "  --turn-delay-ms <ms>     Mock SSE turn chunk delay in ms (hermetic)",
        "  --appimage-cwd           Simulate AppImage /tmp/.mount_Nacho.*/usr cwd (hermetic)",
        "  --wasm                   Compile and load real wasm32-wasip2 acp-remote & codex",
        "  --serve <host:port>      Serve Nacho HTTP/WS/Web UI on this address",
        "  --cmd '<json>'           Execute JSON command and print JSON response (repeatable)",
        "Commands (stdin NDJSON or --cmd):",
        "  {\"cmd\":\"status\"}",
        "  {\"cmd\":\"observe\",\"view\":\"summary|full|model_picker|sidebar|onboarding|composer\"}",
        "  {\"cmd\":\"act\",\"service\":\"...\",\"action_id\":\"...\",\"payload\":{}}",
        "  {\"cmd\":\"call\",\"service\":\"...\",\"method\":\"...\",\"input\":{}}",
        "  {\"cmd\":\"onboard_cloud\"}",
        "  {\"cmd\":\"wait\",\"kind\":\"providers_ready|threads|onboarding_done|idle\",\"timeout_ms\":10000}",
        "  {\"cmd\":\"diagnostics\",\"assert_clean\":true}",
        "  {\"cmd\":\"load_wasm\",\"plugin\":\"acp-remote|acp-harness-codex|runtime-cloudflare\"}",
        "  {\"cmd\":\"restart\"}",
        "  {\"cmd\":\"quit\"}",
    ]
    .join("\n")
}
