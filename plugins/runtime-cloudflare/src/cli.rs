use base64::{Engine, engine::general_purpose::STANDARD};
use nacho_contracts::projects::{ShellRunReq, ShellRunRes};
use nacho_contracts::services;

use crate::host::{Host, HostError, call_json};

const PRELUDE: &str = r#"
set -euo pipefail
umask 077
export PATH="$HOME/.bun/bin:$HOME/.local/bin:$HOME/.volta/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"
export CLOUDFLARE_AUTH_PROFILE=default NO_COLOR=1
unset CF_ACCOUNT_ID CF_API_TOKEN NACHO_API_TOKEN
stage=$(mktemp -d /tmp/nacho-cf.XXXXXXXXXX)
trap 'rm -rf -- "$stage"' EXIT
trap 'exit 130' HUP INT TERM
cd "$stage"
IFS= read -r account
if [[ -n "$account" ]]; then
  [[ -z "${CLOUDFLARE_ACCOUNT_ID:-}" || "$account" == "$CLOUDFLARE_ACCOUNT_ID" ]] || exit 71
  export CLOUDFLARE_ACCOUNT_ID="$account"
fi
decode() {
  if [[ "$OSTYPE" == darwin* ]]; then base64 -D; else base64 --decode; fi
}
"#;

const VERIFY: &str = r#"
unset CLOUDFLARE_API_TOKEN
command -v gh >/dev/null || exit 72
IFS= read -r sums
printf %s "$sums" | decode >SHA256SUMS
decode >bundle.json
gh attestation verify SHA256SUMS --bundle bundle.json --repo OlaHulleberg/nacho \
  --source-ref refs/heads/main --signer-workflow OlaHulleberg/nacho/.github/workflows/deploy-cf-worker.yml
"#;

const STAGE: &str = r#"
IFS= read -r size
head -c "$size" | decode | tar -xzf -
"#;

const INITIAL: &str = r#"
cat > secrets.json
[[ -s secrets.json ]]
cf deploy --prebuilt --secrets-file secrets.json
"#;

pub(crate) enum Command<'a> {
    Version,
    Whoami,
    Login,
    Containers,
    Workers,
    GetWorker,
    Metadata,
    Challenge(&'a str, &'a str),
    Secret(&'a str, &'a str),
    DeleteBootstrap,
    Instances(&'a str),
    Buckets,
    Verify(&'a [u8], &'a [u8]),
    Deploy(&'a str, Option<&'a str>),
}

impl Command<'_> {
    fn timeout_ms(&self) -> u64 {
        match self {
            Self::Deploy(..) => 300_000,
            Self::Login => 120_000,
            Self::Version => 5_000,
            Self::Whoami | Self::Verify(..) => 10_000,
            _ => 15_000,
        }
    }

    fn script(&self, input: &mut String) -> String {
        match self {
            Self::Version => r#"[[ "$(cf --version </dev/null)" == "1.1.0" ]] || exit 73"#.into(),
            Self::Whoami => "cf auth whoami --json".into(),
            Self::Login => r#"[[ -z "${CLOUDFLARE_API_TOKEN:-}" ]] || exit 74
cf auth login --browser --no-device --force --use-keyring"#
                .into(),
            Self::Containers => "cf containers applications list".into(),
            Self::Workers => "cf workers list --per-page 100".into(),
            Self::GetWorker => "cf workers get --worker nacho-host-cf".into(),
            Self::Metadata => format!(
                r#"[[ "$(cf --version)" == "1.1.0" ]] || exit 73
node --input-type=module -e '{}' "$(command -v cf)""#,
                include_str!("cli_metadata.mjs")
            ),
            Self::Challenge(id, proof) => {
                input.push_str(proof);
                format!(
                    "cat >proof.json; cf r2 objects put nacho/enroll/{id} --bucket-name nacho-storage --file proof.json"
                )
            }
            Self::Secret(name, value) => {
                input.push_str(value);
                format!(
                    "cf workers secrets update {name} --worker nacho-host-cf --type secret_text"
                )
            }
            Self::DeleteBootstrap => {
                "cf workers secrets delete NACHO_BOOTSTRAP_TOKEN --worker nacho-host-cf --force"
                    .into()
            }
            Self::Instances(id) => {
                input.push_str(id);
                input.push('\n');
                "IFS= read -r id; cf containers applications instances list --application-id \"$id\"".into()
            }
            Self::Buckets => "cf r2 buckets list --name-contains nacho-storage".into(),
            Self::Verify(sums, bundle) => {
                STANDARD.encode_string(sums, input);
                input.push('\n');
                STANDARD.encode_string(bundle, input);
                VERIFY.into()
            }
            Self::Deploy(files, token) => {
                input.push_str(files);
                if let Some(token) = token {
                    input.push_str(&serde_json::json!({"NACHO_API_TOKEN": token}).to_string());
                    format!("{STAGE}{INITIAL}")
                } else {
                    format!("{STAGE}cf deploy --prebuilt")
                }
            }
        }
    }

    fn failure(&self, status: i32) -> HostError {
        let message = match status {
            71 => "Cloudflare account mismatch. Check CLOUDFLARE_ACCOUNT_ID.",
            72 => "Install GitHub CLI with attestation support to verify the Worker release.",
            73 => "Install cf 1.1.0 to deploy this Worker release.",
            74 => "Invalid CLOUDFLARE_API_TOKEN. Replace or unset it and retry.",
            127 => "Cloudflare CLI not found. Install cf 1.1.0 and retry.",
            _ => match self {
                Self::Verify(..) => {
                    "Worker signature verification failed. Check GitHub CLI attestation support."
                }
                Self::Whoami => "Could not check Cloudflare authentication with cf auth whoami.",
                Self::Login => {
                    "Cloudflare sign-in failed. Retry cf auth login or set CLOUDFLARE_API_TOKEN."
                }
                Self::Deploy(..) => {
                    "Cloudflare prebuilt deployment failed. Check Worker permissions and account settings."
                }
                _ => "Cloudflare inventory unavailable.",
            },
        };
        HostError::new("cloudflare_cli", message)
    }
}

pub(crate) async fn run<H: Host>(
    host: &H,
    account: &str,
    command: Command<'_>,
) -> Result<String, HostError> {
    if matches!(command, Command::Deploy(..)) {
        execute(host, account, Command::Version).await?;
    }
    execute(host, account, command).await
}

pub(crate) fn build_request(account: &str, command: &Command<'_>) -> ShellRunReq {
    let mut input = format!("{account}\n");
    let script = command.script(&mut input);
    ShellRunReq {
        cwd: "/".to_owned(),
        command: format!("{PRELUDE}{script}"),
        stdin: Some(input),
        session_id: None,
        timeout_ms: Some(command.timeout_ms()),
    }
}

pub(crate) fn finish_output(
    command: &Command<'_>,
    result: ShellRunRes,
) -> Result<String, HostError> {
    if matches!(command, Command::GetWorker) && result.exit_code == 1 {
        return Err(worker_error(&format!(
            "{}\n{}",
            result.stderr, result.stdout
        )));
    }
    if result.exit_code == 1 && matches!(command, Command::Buckets) {
        let message = result.stderr.to_ascii_lowercase();
        if message.trim().is_empty()
            || message.contains("enable r2")
            || message.contains("r2 is not enabled")
        {
            return Err(HostError::new("no_r2", "R2 is not enabled."));
        }
        return Err(worker_error(&message));
    }
    if result.exit_code != 0 {
        return Err(command.failure(result.exit_code));
    }
    if matches!(command, Command::Deploy(..)) {
        return Ok(format!("{}\n{}", result.stdout, result.stderr));
    }
    Ok(result.stdout)
}

async fn execute<H: Host>(
    host: &H,
    account: &str,
    command: Command<'_>,
) -> Result<String, HostError> {
    let request = build_request(account, &command);
    let result: ShellRunRes = call_json(host, services::SHELL_LOCAL, "run", &request)
        .await
        .map_err(|_| {
            HostError::new(
                "network",
                "Local Cloudflare command unavailable or timed out.",
            )
        })?;
    finish_output(&command, result)
}

fn worker_error(output: &str) -> HostError {
    let output = output.to_ascii_lowercase();
    let status = serde_json::from_str::<serde_json::Value>(&output)
        .ok()
        .and_then(|v| v["status"].as_u64().or(v["statuscode"].as_u64()));
    let kind = if status == Some(403)
        || ["forbidden", "permission", "access denied", "http 403"]
            .iter()
            .any(|word| output.contains(word))
    {
        "permission"
    } else if status == Some(401) || output.contains("unauthorized") || output.contains("http 401")
    {
        "auth"
    } else if output.contains("timeout")
        || output.contains("timed out")
        || output.contains("network")
    {
        "network"
    } else if status == Some(404)
        || output.lines().any(|line| {
            let line = line.trim_matches(['│', ' ']);
            matches!(
                line,
                "404" | "404 not found" | "http 404" | "http 404 not found" | "status code: 404"
            ) || line.starts_with("404 not found · http ")
                && line.contains("/workers/workers/nacho-host-cf")
        })
    {
        "absent"
    } else {
        "network"
    };
    HostError::new(kind, "Could not confirm Cloudflare Worker status.")
}
