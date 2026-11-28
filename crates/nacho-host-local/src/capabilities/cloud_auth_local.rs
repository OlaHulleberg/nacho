use std::io::Read as _;
use std::path::PathBuf;
use std::process::Stdio;

use nacho_contracts::runtime::{CloudAuthStatusRes, CloudProvisionRes};
use nacho_contracts::services;
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;

const PLUGIN_ID: &str = "nacho.host.cloud-auth-local";
const MISSING_WRANGLER: &str =
    "Cloudflare CLI (`wrangler`) not found — install it with `npm i -g wrangler` or skip to run on this machine.";

pub struct LocalCloudAuthPlugin;

impl LocalCloudAuthPlugin {
    pub fn new() -> Self {
        Self
    }

    async fn status(&self) -> Result<Payload, KernelError> {
        let res = check_whoami().await;
        Payload::json(&res)
    }

    async fn login(&self) -> Result<Payload, KernelError> {
        let existing = check_whoami().await;
        if existing.signed_in {
            return Payload::json(&existing);
        }
        let Some(cmd) = run_wrangler(&["login"], None).await else {
            return Payload::json(&CloudAuthStatusRes {
                signed_in: false,
                account: None,
                worker_url: None,
                message: Some(MISSING_WRANGLER.to_owned()),
            });
        };
        if !cmd.success {
            return Payload::json(&CloudAuthStatusRes {
                signed_in: false,
                account: None,
                worker_url: None,
                message: Some(non_empty_error(&cmd.output, "Cloudflare sign-in was cancelled.")),
            });
        }
        let after = check_whoami().await;
        Payload::json(&after)
    }

    async fn provision(&self) -> Result<Payload, KernelError> {
        let Some(cf_dir) = locate_cf_crate() else {
            return Payload::json(&provision_fail(
                "Could not find `crates/nacho-host-cf` to deploy your Cloudflare worker.",
            ));
        };
        let Some(cmd) = run_wrangler(&["deploy"], Some(&cf_dir)).await else {
            return Payload::json(&provision_fail(MISSING_WRANGLER));
        };
        if !cmd.success {
            return Payload::json(&provision_fail(&non_empty_error(
                &cmd.output,
                "Automatic Cloudflare setup failed.",
            )));
        }
        let account = check_whoami().await.account;
        let worker_url = extract_workers_url(&cmd.output);
        let api_token = if worker_url.is_some() {
            provision_api_token(&cf_dir).await
        } else {
            None
        };
        let ok = worker_url.is_some() && api_token.is_some();
        let message = if ok {
            Some("Cloudflare workspace secured & ready.".to_owned())
        } else if worker_url.is_none() {
            Some("Worker deployed, but no workers.dev URL was returned.".to_owned())
        } else {
            Some("Worker deployed, but setting NACHO_API_TOKEN failed.".to_owned())
        };
        Payload::json(&CloudProvisionRes {
            ok,
            account,
            worker_url,
            api_token,
            message,
        })
    }
}

impl Default for LocalCloudAuthPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginInstance for LocalCloudAuthPlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: PLUGIN_ID.to_owned(),
            version: "0.1.0".to_owned(),
            provides: vec![services::CLOUD_AUTH.to_owned()],
            requires: Vec::new(),
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service(services::CLOUD_AUTH)?;
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        _input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            if service != services::CLOUD_AUTH {
                return Err(KernelError::ServiceNotFound(service.to_owned()));
            }
            match method {
                "status" => self.status().await,
                "login" => self.login().await,
                "provision" => self.provision().await,
                other => Err(KernelError::plugin(
                    "unknown_method",
                    format!("unknown cloud_auth method: {other}"),
                )),
            }
        })
    }
}

struct CmdResult {
    success: bool,
    output: String,
}

async fn check_whoami() -> CloudAuthStatusRes {
    let Some(cmd) = run_wrangler(&["whoami"], None).await else {
        return CloudAuthStatusRes {
            signed_in: false,
            account: None,
            worker_url: None,
            message: Some(MISSING_WRANGLER.to_owned()),
        };
    };
    let signed_in = cmd.success && !cmd.output.to_ascii_lowercase().contains("not authenticated");
    let account = if signed_in {
        extract_account_name(&cmd.output).or_else(|| Some("Cloudflare".to_owned()))
    } else {
        None
    };
    CloudAuthStatusRes {
        signed_in,
        account,
        worker_url: None,
        message: if signed_in {
            None
        } else {
            Some("Not signed in to Cloudflare yet.".to_owned())
        },
    }
}

async fn run_wrangler(args: &[&str], dir: Option<&PathBuf>) -> Option<CmdResult> {
    if let Some(res) = exec_cmd("wrangler", args, dir).await {
        return Some(res);
    }
    let mut npx_args = vec!["--yes", "wrangler"];
    npx_args.extend_from_slice(args);
    exec_cmd("npx", &npx_args, dir).await
}

fn provision_fail(message: &str) -> CloudProvisionRes {
    CloudProvisionRes {
        ok: false,
        account: None,
        worker_url: None,
        api_token: None,
        message: Some(message.to_owned()),
    }
}

async fn provision_api_token(cf_dir: &PathBuf) -> Option<String> {
    let token = generate_token()?;
    let cmd = run_wrangler_stdin(&["secret", "put", "NACHO_API_TOKEN"], Some(cf_dir), &token).await?;
    cmd.success.then_some(token)
}

fn generate_token() -> Option<String> {
    let mut bytes = [0_u8; 32];
    let mut file = std::fs::File::open("/dev/urandom").ok()?;
    file.read_exact(&mut bytes).ok()?;
    let mut hex = String::with_capacity(64);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    Some(hex)
}

async fn run_wrangler_stdin(
    args: &[&str],
    dir: Option<&PathBuf>,
    stdin_data: &str,
) -> Option<CmdResult> {
    if let Some(res) = exec_cmd_stdin("wrangler", args, dir, stdin_data).await {
        return Some(res);
    }
    let mut npx_args = vec!["--yes", "wrangler"];
    npx_args.extend_from_slice(args);
    exec_cmd_stdin("npx", &npx_args, dir, stdin_data).await
}

async fn exec_cmd_stdin(
    program: &str,
    args: &[&str],
    dir: Option<&PathBuf>,
    stdin_data: &str,
) -> Option<CmdResult> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(path) = dir {
        command.current_dir(path);
    }
    let mut child = command.spawn().ok()?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(stdin_data.as_bytes()).await;
    }
    let output = child.wait_with_output().await.ok()?;
    Some(CmdResult {
        success: output.status.success(),
        output: format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    })
}

async fn exec_cmd(program: &str, args: &[&str], dir: Option<&PathBuf>) -> Option<CmdResult> {
    let mut command = Command::new(program);
    command.args(args);
    if let Some(path) = dir {
        command.current_dir(path);
    }
    let output = command.output().await.ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    Some(CmdResult {
        success: output.status.success(),
        output: format!("{stdout}\n{stderr}"),
    })
}

fn locate_cf_crate() -> Option<PathBuf> {
    let candidates = [
        PathBuf::from("crates/nacho-host-cf"),
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../nacho-host-cf"),
    ];
    candidates
        .into_iter()
        .find(|dir| dir.join("wrangler.toml").exists())
}

fn non_empty_error(raw: &str, fallback: &str) -> String {
    if let Some(line) = raw
        .lines()
        .map(str::trim)
        .find(|line| line.contains("[ERROR]") || line.contains("Error:"))
    {
        return line
            .trim_start_matches('✘')
            .trim()
            .trim_start_matches("[ERROR]")
            .trim()
            .to_owned();
    }
    raw.lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.contains("Logs were written to"))
        .map_or_else(|| fallback.to_owned(), str::to_owned)
}

pub fn extract_workers_url(output: &str) -> Option<String> {
    for token in output.split_whitespace() {
        let cleaned = token.trim_matches(|ch: char| ",.;()[]\"'".contains(ch));
        if (cleaned.starts_with("https://") || cleaned.starts_with("http://"))
            && cleaned.contains("workers.dev")
        {
            return Some(cleaned.trim_end_matches('/').to_owned());
        }
    }
    None
}

pub fn extract_account_name(output: &str) -> Option<String> {
    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("│") {
            let cells: Vec<&str> = rest
                .split('│')
                .map(str::trim)
                .filter(|cell| !cell.is_empty())
                .collect();
            if cells.len() >= 2 && cells[0] != "Account Name" && !cells[0].starts_with('─') {
                return Some(cells[0].to_owned());
            }
        }
        if let Some(rest) = trimmed.split("associated with the email ").nth(1) {
            let email = rest.trim().trim_end_matches('.');
            if !email.is_empty() {
                return Some(email.to_owned());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_workers_url_from_deploy_output() {
        let sample = "Published nacho-host-cf\n  https://nacho-host-cf.ola.workers.dev/\n";
        assert_eq!(
            extract_workers_url(sample).as_deref(),
            Some("https://nacho-host-cf.ola.workers.dev")
        );
        assert_eq!(extract_workers_url("nothing here"), None);
    }

    #[test]
    fn extracts_account_from_whoami_output() {
        let sample = "You are logged in with an OAuth Token, associated with the email ola@example.com.\n│ Account Name │ Account ID │\n│ Ola Studio │ 1234abcd │";
        assert_eq!(
            extract_account_name(sample).as_deref(),
            Some("ola@example.com")
        );
        let table_only = "│ Account Name │ Account ID │\n│ Ola Studio │ 1234abcd │";
        assert_eq!(
            extract_account_name(table_only).as_deref(),
            Some("Ola Studio")
        );
    }
}
