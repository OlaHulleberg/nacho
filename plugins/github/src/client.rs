use nacho_contracts::accounts::{AccountProvider, AccountScope, AccountStatus, RegisterAccountReq};
use nacho_contracts::github::{GithubConfig, GithubStatusRes};
use nacho_contracts::http::HttpResponse;
use nacho_contracts::projects::{ShellRunReq, ShellRunRes};
use nacho_contracts::{services, topics};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void};
use crate::manifest::{DEFAULT_API_BASE, ID};
use crate::url::repo_prefix;

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct RepoPermissions {
    pub push: Option<bool>,
    pub triage: Option<bool>,
}

impl RepoPermissions {
    pub(crate) fn can_push(self) -> Option<bool> {
        self.push
    }

    pub(crate) fn can_triage_issues(self) -> Option<bool> {
        match (self.push, self.triage) {
            (Some(true), _) | (_, Some(true)) => Some(true),
            (Some(false), Some(false)) => Some(false),
            _ => None,
        }
    }
}

pub(crate) async fn sync_account<H: Host>(host: &H) -> Result<GithubStatusRes, HostError> {
    let view = match crate::cloud::account(host).await {
        Ok(view) => view,
        Err(error) => {
            unregister_account(host).await;
            return Err(error);
        }
    };
    let status = crate::cloud::status_from_view(&view);
    register_account(host, &status).await;
    Ok(status)
}

pub(crate) fn extract_url_host(url: &str) -> Option<String> {
    let without_scheme = url
        .trim()
        .strip_prefix("https://")
        .or_else(|| url.trim().strip_prefix("http://"))?;
    let authority = without_scheme.split('/').next()?;
    let host = authority.split(':').next()?.trim().to_ascii_lowercase();
    if host.is_empty() { None } else { Some(host) }
}

pub(crate) async fn require_config<H: Host>(host: &H) -> Result<GithubConfig, HostError> {
    crate::cloud::config(host).await
}

async fn gh_cli_token<H: Host>(host: &H, timeout_ms: u64) -> Result<String, HostError> {
    let req = ShellRunReq {
        cwd: ".".to_owned(),
        command: "gh auth token".to_owned(),
        timeout_ms: Some(timeout_ms),
        session_id: None,
        stdin: None,
    };
    let res: ShellRunRes = call_json(host, services::SHELL_LOCAL, "run", &req)
        .await
        .map_err(|error| {
            if matches!(
                error.code.as_str(),
                "service_not_found" | "unknown_service" | "unknown_method"
            ) {
                HostError::new(
                    "github_cli_unavailable",
                    "GitHub CLI import is only available in the desktop app.",
                )
            } else {
                HostError::new(
                    "github_cli_unavailable",
                    "Could not read the GitHub CLI login. Run `gh auth login` and try again.",
                )
            }
        })?;
    let token = res.stdout.trim().to_owned();
    if res.exit_code != 0 || token.is_empty() {
        return Err(HostError::new(
            "github_cli_unavailable",
            "No GitHub CLI login found. Run `gh auth login` and try again.",
        ));
    }
    if token.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
        return Err(HostError::new(
            "github_cli_invalid",
            "GitHub CLI returned an invalid token. Run `gh auth login` and try again.",
        ));
    }
    Ok(token)
}

pub(crate) async fn gh_cli_ready<H: Host>(host: &H) -> bool {
    gh_cli_token(host, 800).await.is_ok()
}

pub(crate) async fn discover_gh_cli_token<H: Host>(host: &H) -> Result<String, HostError> {
    gh_cli_token(host, 4_000).await
}

pub(crate) fn api_base(cfg: &GithubConfig) -> &str {
    cfg.api_base
        .as_deref()
        .filter(|value| !value.is_empty())
        .unwrap_or(DEFAULT_API_BASE)
        .trim_end_matches('/')
}

pub(crate) fn config_marker(cfg: &GithubConfig) -> String {
    format!(
        "cloud:{}:{}",
        cfg.credential_generation.unwrap_or_default(),
        cfg.policy_revision.unwrap_or_default()
    )
}

pub(crate) fn account_label(cfg: &GithubConfig) -> String {
    cfg.account
        .clone()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "github".to_owned())
}

pub(crate) async fn request_json<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> Result<Value, HostError> {
    let url = request_url(cfg, path);
    let resp = send_request(host, cfg, method, &url, body).await?;
    parse_github_response(&url, &resp)
}

pub(crate) async fn request_json_optional<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    method: &str,
    path: &str,
) -> Result<Option<Value>, HostError> {
    let url = request_url(cfg, path);
    let resp = send_request(host, cfg, method, &url, None).await?;
    if resp.status == 404 {
        return Ok(None);
    }
    parse_github_response(&url, &resp).map(Some)
}

fn request_url(cfg: &GithubConfig, path: &str) -> String {
    if path.starts_with("http://") || path.starts_with("https://") {
        path.to_owned()
    } else {
        format!("{}/{}", api_base(cfg), path.trim_start_matches('/'))
    }
}

async fn send_request<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    method: &str,
    url: &str,
    body: Option<&Value>,
) -> Result<HttpResponse, HostError> {
    let base = api_base(cfg);
    let relative = url
        .strip_prefix(base)
        .filter(|path| path.starts_with('/'))
        .ok_or_else(|| {
            HostError::new(
                "invalid_argument",
                "GitHub requests must use relative API paths.",
            )
        })?;
    crate::cloud::api_request(host, cfg, method, relative, body).await
}

fn parse_github_response(url: &str, resp: &HttpResponse) -> Result<Value, HostError> {
    if resp.status >= 400 {
        let detail = serde_json::from_str::<Value>(&resp.body)
            .ok()
            .and_then(|val| {
                val.get("message")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| resp.body.chars().take(240).collect());
        return Err(HostError::new(
            "github_http_error",
            format!("GitHub API {url} returned {}: {detail}", resp.status),
        ));
    }
    if resp.body.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(&resp.body)
        .map_err(|error| HostError::new("github_decode", error.to_string()))
}

pub(crate) async fn repo_permissions<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    owner: &str,
    repo: &str,
) -> Result<RepoPermissions, HostError> {
    let prefix = repo_prefix(owner, repo)?;
    let Some(res) = request_json_optional(host, cfg, "GET", &prefix).await? else {
        return Err(HostError::new(
            "github_repo_not_found",
            format!("Repository {owner}/{repo} was not found or is not accessible."),
        ));
    };
    let Some(permissions) = res.get("permissions").and_then(Value::as_object) else {
        return Ok(RepoPermissions::default());
    };
    Ok(RepoPermissions {
        push: permissions.get("push").and_then(Value::as_bool),
        triage: permissions.get("triage").and_then(Value::as_bool),
    })
}

pub(crate) fn status_from_config(cfg: Option<&GithubConfig>) -> GithubStatusRes {
    match cfg {
        Some(config) => GithubStatusRes {
            connected: true,
            account: config.account.clone(),
            auth_mode: Some(config.auth_mode),
            app_id: config.app_id.clone(),
            installation_id: config.installation_id.clone(),
            api_base: config
                .api_base
                .clone()
                .unwrap_or_else(|| DEFAULT_API_BASE.to_owned()),
        },
        None => GithubStatusRes {
            connected: false,
            account: None,
            auth_mode: None,
            app_id: None,
            installation_id: None,
            api_base: DEFAULT_API_BASE.to_owned(),
        },
    }
}

pub(crate) async fn unregister_account<H: Host>(host: &H) {
    let _ = call_void(
        host,
        services::ACCOUNTS,
        "unregister",
        &json!({"id":"github"}),
    )
    .await;
}

pub(crate) async fn register_account<H: Host>(host: &H, status: &GithubStatusRes) {
    let req = RegisterAccountReq {
        provider: AccountProvider {
            id: "github".to_owned(),
            plugin_id: ID.to_owned(),
            service: services::GITHUB.to_owned(),
            label: "GitHub".to_owned(),
            icon: "git-branch".to_owned(),
            scope: AccountScope::Integration,
            priority: 0,
            status: if status.connected {
                AccountStatus::SignedIn
            } else {
                AccountStatus::SignedOut
            },
            identity: status.account.clone(),
            detail: None,
            sign_in_action: None,
            sign_out_action: None,
        },
    };
    let _ = call_void(host, services::ACCOUNTS, "register", &req).await;
}

pub(crate) async fn emit_updated<H: Host>(host: &H, status: &GithubStatusRes) {
    let payload = json!({
        "connected": status.connected,
        "account": &status.account,
    });
    let _ = host.emit(topics::GITHUB_UPDATED, payload.clone()).await;
    let _ = host.emit(topics::UI_UPDATED, payload).await;
}
