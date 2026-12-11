use nacho_contracts::projects::{ShellRunReq, ShellRunRes};
use nacho_contracts::services;

use crate::host::{Host, HostError, call_json};

const WORKER_DIR: &str = "plugins/runtime-cloudflare/worker";
const R2_BUCKET: &str = "nacho-storage";
const SHELL_TIMEOUT_MS: u64 = 600_000;
pub(crate) const REQUIRED_WORKER_API: u32 = 2;

pub(crate) struct ProvisionedWorker {
    pub account: String,
    pub worker_url: String,
    pub api_token: String,
}

pub(crate) async fn login<H: Host>(host: &H) -> Result<String, HostError> {
    if let Some(account) = whoami(host).await? {
        return Ok(account);
    }
    let res = run_wrangler(host, ".", "login", None).await?;
    if res.exit_code != 0 {
        return Err(HostError::new(
            "cloudflare_auth",
            non_empty_error(&combined(&res), "Cloudflare sign-in was cancelled."),
        ));
    }
    whoami(host)
        .await?
        .ok_or_else(|| HostError::new("cloudflare_auth", "Cloudflare sign-in was not completed."))
}

pub(crate) async fn provision<H: Host>(
    host: &H,
    fallback_account: String,
) -> Result<ProvisionedWorker, HostError> {
    let dir = resolve_worker_dir(host).await?;
    let worker_url = deploy_worker(host, &dir).await?.ok_or_else(|| {
        HostError::new(
            "cloudflare_provision",
            "Worker deployed, but no workers.dev URL was returned.",
        )
    })?;
    let api_token = generate_token(host).await?;
    let secret = run_wrangler(
        host,
        &dir,
        "secret put NACHO_API_TOKEN",
        Some(api_token.clone()),
    )
    .await?;
    if secret.exit_code != 0 {
        return Err(HostError::new(
            "cloudflare_provision",
            non_empty_error(
                &combined(&secret),
                "Worker deployed, but setting NACHO_API_TOKEN failed.",
            ),
        ));
    }
    let account = whoami(host)
        .await
        .ok()
        .flatten()
        .unwrap_or(fallback_account);
    Ok(ProvisionedWorker {
        account,
        worker_url,
        api_token,
    })
}

pub(crate) async fn redeploy<H: Host>(
    host: &H,
    existing_url: &str,
) -> Result<String, HostError> {
    let dir = resolve_worker_dir(host).await?;
    let deployed_url = deploy_worker(host, &dir).await?;
    Ok(deployed_url.unwrap_or_else(|| existing_url.to_owned()))
}

async fn deploy_worker<H: Host>(host: &H, dir: &str) -> Result<Option<String>, HostError> {
    ensure_r2_storage(host, dir).await;
    let mut deploy = run_wrangler(host, dir, "deploy", None).await?;
    if deploy.exit_code != 0 && should_fallback_isolate(&combined(&deploy)) {
        deploy = run_wrangler(host, dir, "deploy -c wrangler.isolate.toml", None).await?;
    }
    if deploy.exit_code != 0 {
        return Err(HostError::new(
            "cloudflare_provision",
            non_empty_error(&combined(&deploy), "Automatic Cloudflare setup failed."),
        ));
    }
    Ok(extract_workers_url(&combined(&deploy)))
}

pub(crate) async fn whoami<H: Host>(host: &H) -> Result<Option<String>, HostError> {
    let res = run_wrangler(host, ".", "whoami", None).await?;
    let text = combined(&res);
    let signed_in = res.exit_code == 0 && !text.to_ascii_lowercase().contains("not authenticated");
    if signed_in {
        Ok(Some(
            extract_account_name(&text).unwrap_or_else(|| "Cloudflare".to_owned()),
        ))
    } else {
        Ok(None)
    }
}

async fn resolve_worker_dir<H: Host>(host: &H) -> Result<String, HostError> {
    let cmd = format!(
        "if [ -f {WORKER_DIR}/wrangler.toml ]; then printf '%s' {WORKER_DIR}; \
         elif [ -f worker/wrangler.toml ]; then printf '%s' worker; else exit 1; fi"
    );
    let res = run_shell(host, ".", &cmd, None).await?;
    let path = res.stdout.trim();
    if res.exit_code == 0 && !path.is_empty() {
        return Ok(path.to_owned());
    }
    if let Some(found) = resolve_native_worker_dir() {
        return Ok(found);
    }
    Err(HostError::new(
        "cloudflare_provision",
        format!("Could not find `{WORKER_DIR}/wrangler.toml` to deploy your Cloudflare worker."),
    ))
}

#[cfg(feature = "native")]
fn resolve_native_worker_dir() -> Option<String> {
    if let Ok(env_dir) = std::env::var("NACHO_CLOUDFLARE_WORKER_DIR") {
        let candidate = std::path::PathBuf::from(env_dir.trim());
        if candidate.join("wrangler.toml").is_file() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    let exe = std::env::current_exe().ok()?;
    let canonical = std::fs::canonicalize(&exe).unwrap_or(exe);
    find_worker_dir_from_ancestors(&canonical)
}

#[cfg(not(feature = "native"))]
fn resolve_native_worker_dir() -> Option<String> {
    None
}

#[cfg(feature = "native")]
pub(crate) fn find_worker_dir_from_ancestors(start: &std::path::Path) -> Option<String> {
    for ancestor in start.ancestors() {
        let candidate = ancestor.join(WORKER_DIR);
        if candidate.join("wrangler.toml").is_file() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

async fn generate_token<H: Host>(host: &H) -> Result<String, HostError> {
    let res = run_shell(host, ".", "od -An -tx1 -N32 /dev/urandom | tr -d ' \\n'", None).await?;
    let token = res.stdout.trim().to_owned();
    if res.exit_code == 0 && token.len() >= 32 {
        Ok(token)
    } else {
        Err(HostError::new(
            "cloudflare_provision",
            "Failed to generate NACHO_API_TOKEN.",
        ))
    }
}

const WRANGLER_MISSING_MSG: &str = "Wrangler CLI not found (checked wrangler, npx, bunx, bun, pnpm, yarn). Install wrangler, Node.js/npm, or Bun.";
const WRANGLER_PATH_PREFIX: &str = "PATH=\"$HOME/.cargo/bin:$HOME/.bun/bin:$HOME/.local/share/mise/shims:$HOME/.volta/bin:$HOME/.fnm/aliases/default/bin:$HOME/.local/bin:$PATH\"";

fn wrangler_dispatch_body(prefix: &str, args: &str, fail_stmt: &str) -> String {
    format!(
        "if command -v wrangler >/dev/null 2>&1; then {prefix}wrangler {args}; \
         elif command -v npx >/dev/null 2>&1; then {prefix}npx --yes wrangler {args}; \
         elif command -v bunx >/dev/null 2>&1; then {prefix}bunx wrangler {args}; \
         elif command -v bun >/dev/null 2>&1; then {prefix}bun x wrangler {args}; \
         elif command -v pnpm >/dev/null 2>&1; then {prefix}pnpm dlx wrangler {args}; \
         elif command -v yarn >/dev/null 2>&1; then {prefix}yarn dlx wrangler {args}; \
         else printf '%s\\n' '{WRANGLER_MISSING_MSG}' >&2; {fail_stmt}; fi"
    )
}

pub(crate) fn wrangler_shell_command(subcommand: &str, use_exec: bool) -> String {
    let prefix = if use_exec { "exec " } else { "" };
    let body = wrangler_dispatch_body(prefix, subcommand, "exit 127");
    format!("{WRANGLER_PATH_PREFIX}; {body}")
}

fn wrangler_shell_fn() -> String {
    let body = wrangler_dispatch_body("", "\"$@\"", "return 127");
    format!("{WRANGLER_PATH_PREFIX}; run_w() {{ {body}; }}")
}

async fn run_wrangler<H: Host>(
    host: &H,
    cwd: &str,
    subcommand: &str,
    stdin: Option<String>,
) -> Result<ShellRunRes, HostError> {
    let cmd = wrangler_shell_command(subcommand, false);
    run_shell(host, cwd, &cmd, stdin).await
}

async fn run_shell<H: Host>(
    host: &H,
    cwd: &str,
    command: &str,
    stdin: Option<String>,
) -> Result<ShellRunRes, HostError> {
    let req = ShellRunReq {
        cwd: cwd.to_owned(),
        command: command.to_owned(),
        timeout_ms: Some(SHELL_TIMEOUT_MS),
        session_id: None,
        stdin,
    };
    call_json(host, services::SHELL_LOCAL, "run", &req).await
}

async fn ensure_r2_storage<H: Host>(host: &H, cwd: &str) {
    let fn_def = wrangler_shell_fn();
    let cmd = format!(
        "{fn_def}; \
         run_w r2 bucket create {R2_BUCKET} >/dev/null 2>&1 || true; \
         run_w r2 bucket lifecycle add {R2_BUCKET} nacho-sessions-ttl sessions/ --expire-days 7 --abort-multipart-days 1 -y >/dev/null 2>&1 || true; \
         run_w r2 bucket lifecycle add {R2_BUCKET} nacho-cache-ttl cache/ --expire-days 14 --abort-multipart-days 1 -y >/dev/null 2>&1 || true"
    );
    let _ = run_shell(host, cwd, &cmd, None).await;
}

fn should_fallback_isolate(output: &str) -> bool {
    let lower = output.to_ascii_lowercase();
    lower.contains("container")
        || lower.contains("paid plan")
        || lower.contains("workers paid")
        || lower.contains("docker")
        || lower.contains("registry")
        || lower.contains("r2")
}

fn combined(res: &ShellRunRes) -> String {
    format!("{}\n{}", res.stdout, res.stderr)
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

pub(crate) fn extract_workers_url(output: &str) -> Option<String> {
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

pub(crate) fn extract_account_name(output: &str) -> Option<String> {
    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix('│') {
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
