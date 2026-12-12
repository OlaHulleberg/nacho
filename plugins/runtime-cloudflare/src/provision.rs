use nacho_contracts::projects::{LocalFsReadReq, LocalFsReadRes, ShellRunReq, ShellRunRes};
use nacho_contracts::services;

use crate::cf_auth_store;
use crate::deploy::{self, DownloadedBundle};
use crate::host::{Host, HostError, call_json};

const MISSING_TOKEN_MSG: &str =
    "Cloudflare API token not found. Sign in to Cloudflare again or set CLOUDFLARE_API_TOKEN.";

const WORKER_DIR: &str = "plugins/runtime-cloudflare/worker";
pub(crate) const WORKER_NAME: &str = "nacho-host-cf";
pub(crate) const R2_BUCKET: &str = "nacho-storage";
const SHELL_TIMEOUT_MS: u64 = 600_000;
pub(crate) const REQUIRED_WORKER_API: u32 = 5;

pub(crate) struct ProvisionedWorker {
    pub account: String,
    pub worker_url: String,
    pub api_token: String,
}

pub(crate) async fn login<H: Host>(host: &H) -> Result<String, HostError> {
    if let Some(account) = whoami(host).await? {
        return Ok(account);
    }
    let cmd = cf_login_shell_command(false);
    let res = run_shell(host, ".", &cmd, None).await?;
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
    if let Some(dev_dir) = explicit_dev_worker_dir(host).await {
        return provision_from_dir(host, &dev_dir, fallback_account).await;
    }
    match deploy::download_prebuilt_bundle(host).await {
        Ok(bundle) => provision_from_bundle(host, &bundle, fallback_account).await,
        Err(bundle_err) => {
            if let Ok(dir) = resolve_worker_dir(host).await {
                return provision_from_dir(host, &dir, fallback_account).await;
            }
            Err(bundle_err)
        }
    }
}

async fn provision_from_bundle<H: Host>(
    host: &H,
    bundle: &DownloadedBundle,
    fallback_account: String,
) -> Result<ProvisionedWorker, HostError> {
    if let Some(creds) = cf_auth_store::load_credentials(host).await {
        let token = generate_api_token(host).await?;
        match deploy::provision_via_api_with_creds(
            host,
            creds,
            bundle,
            fallback_account.clone(),
            token,
        )
        .await
        {
            Ok(worker) => return Ok(worker),
            Err(api_err) => {
                if let Ok(worker) =
                    provision_from_staged_bundle(host, bundle, fallback_account).await
                {
                    return Ok(worker);
                }
                return Err(api_err);
            }
        }
    }
    provision_from_staged_bundle(host, bundle, fallback_account)
        .await
        .map_err(map_missing_creds_fallback_error)
}

async fn provision_from_dir<H: Host>(
    host: &H,
    dir: &str,
    fallback_account: String,
) -> Result<ProvisionedWorker, HostError> {
    let worker_url = deploy_worker(host, dir).await?.ok_or_else(|| {
        HostError::new(
            "cloudflare_provision",
            "Worker deployed, but no workers.dev URL was returned.",
        )
    })?;
    let api_token = generate_token(host).await?;
    put_worker_secret(host, dir, "NACHO_API_TOKEN", &api_token).await?;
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

async fn put_worker_secret<H: Host>(
    host: &H,
    dir: &str,
    name: &str,
    value: &str,
) -> Result<(), HostError> {
    let cmd = cf_or_wrangler_command(
        &format!("workers secrets update {name} --worker {WORKER_NAME} --type secret_text --text \"$(cat)\""),
        &format!("secret put {name}"),
    );
    let secret = run_shell(host, dir, &cmd, Some(value.to_owned())).await?;
    if secret.exit_code != 0 {
        return Err(HostError::new(
            "cloudflare_provision",
            non_empty_error(
                &combined(&secret),
                "Worker deployed, but setting NACHO_API_TOKEN failed.",
            ),
        ));
    }
    Ok(())
}

pub(crate) async fn redeploy<H: Host>(
    host: &H,
    existing_url: &str,
) -> Result<String, HostError> {
    if let Some(dev_dir) = explicit_dev_worker_dir(host).await {
        let deployed_url = deploy_worker(host, &dev_dir).await?;
        return Ok(deployed_url.unwrap_or_else(|| existing_url.to_owned()));
    }
    match deploy::download_prebuilt_bundle(host).await {
        Ok(bundle) => redeploy_from_bundle(host, &bundle, existing_url).await,
        Err(bundle_err) => {
            if let Ok(dir) = resolve_worker_dir(host).await {
                let deployed_url = deploy_worker(host, &dir).await?;
                return Ok(deployed_url.unwrap_or_else(|| existing_url.to_owned()));
            }
            Err(bundle_err)
        }
    }
}

async fn redeploy_from_bundle<H: Host>(
    host: &H,
    bundle: &DownloadedBundle,
    existing_url: &str,
) -> Result<String, HostError> {
    if let Some(creds) = cf_auth_store::load_credentials(host).await {
        match deploy::update_via_api_with_creds(host, creds, bundle, existing_url).await {
            Ok(url) => return Ok(url),
            Err(api_err) => {
                if let Ok(url) = redeploy_from_staged_bundle(host, bundle, existing_url).await {
                    return Ok(url);
                }
                return Err(api_err);
            }
        }
    }
    redeploy_from_staged_bundle(host, bundle, existing_url)
        .await
        .map_err(map_missing_creds_fallback_error)
}

fn map_missing_creds_fallback_error(err: HostError) -> HostError {
    let lower = err.message.to_ascii_lowercase();
    if lower.contains("not authenticated")
        || lower.contains("not logged in")
        || lower.contains("authentication error")
        || lower.contains("wrangler cli not found")
        || err.code == "unknown"
        || err.code == "missing"
    {
        return HostError::new("cloudflare_auth", MISSING_TOKEN_MSG);
    }
    err
}

#[cfg(feature = "native")]
async fn redeploy_from_staged_bundle<H: Host>(
    host: &H,
    bundle: &DownloadedBundle,
    existing_url: &str,
) -> Result<String, HostError> {
    let dir = deploy::stage_prebuilt_bundle_dir(bundle)?;
    let dir_str = dir.to_string_lossy().into_owned();
    let res = deploy_worker(host, &dir_str).await;
    let _ = std::fs::remove_dir_all(&dir);
    Ok(res?.unwrap_or_else(|| existing_url.to_owned()))
}

#[cfg(not(feature = "native"))]
async fn redeploy_from_staged_bundle<H: Host>(
    host: &H,
    bundle: &DownloadedBundle,
    existing_url: &str,
) -> Result<String, HostError> {
    let dir = deploy::stage_prebuilt_bundle_via_host(host, bundle).await?;
    let res = deploy_worker(host, &dir).await;
    deploy::cleanup_staged_bundle_via_host(host, &dir).await;
    Ok(res?.unwrap_or_else(|| existing_url.to_owned()))
}

#[cfg(feature = "native")]
async fn provision_from_staged_bundle<H: Host>(
    host: &H,
    bundle: &DownloadedBundle,
    fallback_account: String,
) -> Result<ProvisionedWorker, HostError> {
    let dir = deploy::stage_prebuilt_bundle_dir(bundle)?;
    let dir_str = dir.to_string_lossy().into_owned();
    let res = provision_from_dir(host, &dir_str, fallback_account).await;
    let _ = std::fs::remove_dir_all(&dir);
    res
}

#[cfg(not(feature = "native"))]
async fn provision_from_staged_bundle<H: Host>(
    host: &H,
    bundle: &DownloadedBundle,
    fallback_account: String,
) -> Result<ProvisionedWorker, HostError> {
    let dir = deploy::stage_prebuilt_bundle_via_host(host, bundle).await?;
    let res = provision_from_dir(host, &dir, fallback_account).await;
    deploy::cleanup_staged_bundle_via_host(host, &dir).await;
    res
}

async fn explicit_dev_worker_dir<H: Host>(host: &H) -> Option<String> {
    let dir = cf_auth_store::read_env_var(host, "NACHO_CLOUDFLARE_WORKER_DIR").await?;
    let req = LocalFsReadReq {
        root: dir.clone(),
        path: "wrangler.toml".to_owned(),
        start_line: Some(1),
        end_line: Some(1),
        full: false,
    };
    call_json::<_, _, LocalFsReadRes>(host, services::FS_LOCAL, "read", &req)
        .await
        .ok()?;
    Some(dir)
}

async fn generate_api_token<H: Host>(host: &H) -> Result<String, HostError> {
    if let Some(tok) = generate_native_token() {
        return Ok(tok);
    }
    generate_token(host).await
}

#[cfg(feature = "native")]
fn generate_native_token() -> Option<String> {
    use std::io::Read as _;
    let mut file = std::fs::File::open("/dev/urandom").ok()?;
    let mut buf = [0_u8; 32];
    file.read_exact(&mut buf).ok()?;
    let mut hex = String::with_capacity(64);
    for b in buf {
        hex.push_str(&format!("{b:02x}"));
    }
    Some(hex)
}

#[cfg(not(feature = "native"))]
fn generate_native_token() -> Option<String> {
    None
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
    let cmd = cf_or_wrangler_command("auth whoami", "whoami");
    let res = run_shell(host, ".", &cmd, None).await?;
    let text = combined(&res);
    if res.exit_code != 0 {
        return Ok(None);
    }
    if let Some(cf_auth) = parse_cf_whoami(&text) {
        return Ok(cf_auth);
    }
    let signed_in = !text.to_ascii_lowercase().contains("not authenticated");
    if signed_in {
        Ok(Some(
            extract_account_name(&text).unwrap_or_else(|| "Cloudflare".to_owned()),
        ))
    } else {
        Ok(None)
    }
}

pub(crate) fn parse_cf_whoami(output: &str) -> Option<Option<String>> {
    let start = output.find('{')?;
    let end = output.rfind('}')?;
    if end <= start {
        return None;
    }
    let val: serde_json::Value = serde_json::from_str(&output[start..=end]).ok()?;
    let authed = val.get("authenticated").and_then(serde_json::Value::as_bool)?;
    if !authed {
        return Some(None);
    }
    if let Some(email) = val
        .get("email")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(Some(email.to_owned()));
    }
    let account = val
        .get("accounts")
        .and_then(serde_json::Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|acc| acc.get("name"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| "Cloudflare".to_owned());
    Some(Some(account))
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

pub(crate) fn cf_or_wrangler_command(cf_args: &str, wrangler_args: &str) -> String {
    let fallback = wrangler_dispatch_body("", wrangler_args, "exit 127");
    format!(
        "{WRANGLER_PATH_PREFIX}; \
         if command -v cf >/dev/null 2>&1; then cf {cf_args}; \
         else {fallback}; fi"
    )
}

pub(crate) fn cf_login_shell_command(use_exec: bool) -> String {
    let prefix = if use_exec { "exec " } else { "" };
    let fallback = wrangler_dispatch_body(prefix, "login --browser=false", "exit 127");
    format!(
        "{WRANGLER_PATH_PREFIX}; \
         if command -v cf >/dev/null 2>&1; then {prefix}cf auth login --no-browser --no-device; \
         else {fallback}; fi"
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
         if command -v cf >/dev/null 2>&1; then \
           cf r2 buckets create --name {R2_BUCKET} >/dev/null 2>&1 || true; \
         else \
           run_w r2 bucket create {R2_BUCKET} >/dev/null 2>&1 || true; \
         fi; \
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
