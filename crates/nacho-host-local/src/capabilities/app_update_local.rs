use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use cargo_packager_updater::{
    Config, RemoteRelease, UpdaterBuilder, semver::Version, url::Url,
};
use nacho_contracts::app_update::{
    AppEnvironment, AvailableUpdate, CheckUpdateReq, CheckUpdateRes, InstallKind, InstallUpdateReq,
    InstallUpdateRes,
};
use nacho_contracts::services;
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use reqwest::StatusCode;
use reqwest::header::{ACCEPT, ETAG, IF_NONE_MATCH};

const PLUGIN_ID: &str = "nacho.host.app-update-local";
const DEFAULT_TIMEOUT_SECS: u64 = 20;
const RELAUNCH_DELAY_MS: u64 = 250;

#[derive(Clone)]
struct CachedFeed {
    resolved_url: String,
    target: String,
    etag: String,
    release: Option<RemoteRelease>,
}

pub struct LocalAppUpdatePlugin {
    client: reqwest::Client,
    cache: Mutex<Option<CachedFeed>>,
}

impl LocalAppUpdatePlugin {
    pub fn new() -> Self {
        Self {
            client: build_http_client(),
            cache: Mutex::new(None),
        }
    }
}

fn build_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(format!("nacho-app-updater/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

impl Default for LocalAppUpdatePlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginInstance for LocalAppUpdatePlugin {
    fn icon(&self) -> Option<&'static str> {
        Some(include_str!("icons/app_update_local.svg"))
    }

    fn describe(&self) -> Manifest {
        Manifest {
            id: PLUGIN_ID.to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            provides: vec![services::APP_UPDATE.to_owned()],
            requires: Vec::new(),
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service(services::APP_UPDATE)?;
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            if service != services::APP_UPDATE {
                return Err(KernelError::ServiceNotFound(service.to_owned()));
            }
            match method {
                "get_environment" => Payload::json(&detect_environment()),
                "check_update" => {
                    let req: CheckUpdateReq = input.parse_json()?;
                    let res = check_update_with_cache(&self.client, &self.cache, req).await?;
                    Payload::json(&res)
                }
                "install_update" => {
                    let req: InstallUpdateReq = input.parse_json()?;
                    let res = install_update_async(req).await?;
                    Payload::json(&res)
                }
                other => Err(KernelError::plugin(
                    "unknown_method",
                    format!("unknown app_update method: {other}"),
                )),
            }
        })
    }
}

pub fn detect_environment() -> AppEnvironment {
    let version = current_version_string();
    let target = cargo_packager_updater::target();
    let disabled = env_truthy("NACHO_DISABLE_SELF_UPDATE");
    let kind = detect_install_kind();
    build_environment(version, target, kind, disabled)
}

fn detect_install_kind() -> InstallKind {
    if cfg!(target_os = "linux") && Path::new("/.flatpak-info").exists() {
        return InstallKind::Flatpak;
    }
    if cfg!(target_os = "linux")
        && std::env::var_os("APPIMAGE").is_some_and(|v| !v.is_empty())
    {
        return InstallKind::AppImage;
    }
    if cfg!(target_os = "macos")
        && std::env::current_exe()
            .ok()
            .is_some_and(|p| macos_bundle_root(&p).is_some())
    {
        return InstallKind::MacOsApp;
    }
    if cfg!(windows) {
        return InstallKind::WindowsInstaller;
    }
    InstallKind::Standalone
}

fn current_version_string() -> String {
    std::env::var("NACHO_APP_VERSION")
        .ok()
        .or_else(|| option_env!("NACHO_APP_VERSION").map(str::to_owned))
        .map(|s| s.trim().trim_start_matches('v').to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned())
}

fn env_truthy(name: &str) -> bool {
    std::env::var(name)
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

fn macos_bundle_root(exe: &Path) -> Option<PathBuf> {
    let normalized = exe.to_string_lossy().replace('\\', "/");
    let idx = normalized.find(".app/Contents/MacOS/")?;
    Some(PathBuf::from(&normalized[..idx + 4]))
}

fn build_environment(
    current_version: String,
    target: Option<String>,
    install_kind: InstallKind,
    disabled: bool,
) -> AppEnvironment {
    let (supported, hint) = match install_kind {
        InstallKind::Flatpak => (
            false,
            Some("Managed by Flatpak — update via Software or `flatpak update`.".to_owned()),
        ),
        InstallKind::AppImage | InstallKind::MacOsApp | InstallKind::WindowsInstaller => {
            (true, None)
        }
        InstallKind::Standalone => (
            false,
            Some(
                "Update via your package manager or install an AppImage / native app bundle."
                    .to_owned(),
            ),
        ),
    };
    if disabled {
        return AppEnvironment {
            current_version,
            target,
            install_kind,
            self_update_supported: false,
            managed_hint: Some("Self-update disabled by environment.".to_owned()),
        };
    }
    AppEnvironment {
        current_version,
        target,
        install_kind,
        self_update_supported: supported,
        managed_hint: hint,
    }
}

fn parse_endpoints(raw: &[String]) -> Result<Vec<Url>, KernelError> {
    if raw.is_empty() {
        return Err(KernelError::plugin("invalid_endpoint", "no update endpoints provided"));
    }
    let mut urls = Vec::with_capacity(raw.len());
    for entry in raw {
        let trimmed = entry.trim();
        let url = Url::parse(trimmed).map_err(|err| {
            KernelError::plugin("invalid_endpoint", format!("invalid update URL `{trimmed}`: {err}"))
        })?;
        let is_https = url.scheme() == "https";
        let is_loopback_http = url.scheme() == "http"
            && matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
        if !is_https && !is_loopback_http {
            return Err(KernelError::plugin(
                "insecure_endpoint",
                format!("update endpoint must use https: {trimmed}"),
            ));
        }
        urls.push(url);
    }
    Ok(urls)
}

fn parse_current_version(env: &AppEnvironment) -> Result<Version, KernelError> {
    Version::parse(env.current_version.trim_start_matches('v')).map_err(|err| {
        KernelError::plugin(
            "invalid_version",
            format!("invalid current version `{}`: {err}", env.current_version),
        )
    })
}

fn build_config(endpoints: Vec<Url>, pubkey: String) -> Config {
    Config {
        endpoints,
        pubkey,
        windows: None,
    }
}

fn resolve_endpoint_url(
    url: &Url,
    current_version: &str,
    os_target: &str,
    arch: &str,
) -> Result<Url, KernelError> {
    let encoded_version = current_version.replace('+', "%2B");
    url.as_str()
        .replace("%7B%7Bcurrent_version%7D%7D", &encoded_version)
        .replace("%7B%7Btarget%7D%7D", os_target)
        .replace("%7B%7Barch%7D%7D", arch)
        .replace("{{current_version}}", &encoded_version)
        .replace("{{target}}", os_target)
        .replace("{{arch}}", arch)
        .parse()
        .map_err(|err| KernelError::plugin("invalid_endpoint", format!("invalid update URL: {err}")))
}

fn split_target(json_target: &str) -> Result<(&str, &str), KernelError> {
    json_target
        .split_once('-')
        .ok_or_else(|| KernelError::plugin("updater_init", format!("unsupported target `{json_target}`")))
}

fn cached_entry_for(
    cache: &Mutex<Option<CachedFeed>>,
    resolved_url: &str,
    target: &str,
) -> Option<CachedFeed> {
    cache
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .filter(|entry| entry.resolved_url == resolved_url && entry.target == target)
        .cloned()
}

fn store_cache_entry(cache: &Mutex<Option<CachedFeed>>, entry: Option<CachedFeed>) {
    *cache.lock().unwrap_or_else(PoisonError::into_inner) = entry;
}

fn header_etag(headers: &reqwest::header::HeaderMap) -> Option<String> {
    headers
        .get(ETAG)
        .and_then(|val| val.to_str().ok())
        .map(str::trim)
        .filter(|val| !val.is_empty())
        .map(str::to_owned)
}

enum FeedOutcome {
    Release(Option<RemoteRelease>),
    RetryNext(String),
}

fn build_cached_feed(
    url_str: &str,
    json_target: &str,
    etag: Option<String>,
    release: Option<RemoteRelease>,
) -> Option<CachedFeed> {
    etag.map(|tag| CachedFeed {
        resolved_url: url_str.to_owned(),
        target: json_target.to_owned(),
        etag: tag,
        release,
    })
}

fn handle_not_modified(
    cache: &Mutex<Option<CachedFeed>>,
    prior: Option<CachedFeed>,
    etag: Option<String>,
) -> FeedOutcome {
    let Some(mut entry) = prior else {
        return FeedOutcome::RetryNext("HTTP 304 without cached feed".to_owned());
    };
    if let Some(next_etag) = etag {
        entry.etag = next_etag;
        store_cache_entry(cache, Some(entry.clone()));
    }
    FeedOutcome::Release(entry.release)
}

async fn fetch_feed_endpoint(
    client: &reqwest::Client,
    cache: &Mutex<Option<CachedFeed>>,
    url: &Url,
    json_target: &str,
    timeout: Duration,
) -> FeedOutcome {
    let url_str = url.as_str();
    let prior = cached_entry_for(cache, url_str, json_target);
    let mut builder = client
        .get(url.clone())
        .header(ACCEPT, "application/json")
        .timeout(timeout);
    if let Some(entry) = &prior {
        builder = builder.header(IF_NONE_MATCH, &entry.etag);
    }
    let response = match builder.send().await {
        Ok(resp) => resp,
        Err(err) => return FeedOutcome::RetryNext(err.to_string()),
    };
    let status = response.status();
    let etag = header_etag(response.headers());
    if status == StatusCode::NOT_MODIFIED {
        return handle_not_modified(cache, prior, etag);
    }
    if status == StatusCode::NO_CONTENT {
        store_cache_entry(cache, build_cached_feed(url_str, json_target, etag, None));
        return FeedOutcome::Release(None);
    }
    if !status.is_success() {
        return FeedOutcome::RetryNext(format!("HTTP {status}"));
    }
    let bytes = match response.bytes().await {
        Ok(bytes) => bytes,
        Err(err) => return FeedOutcome::RetryNext(err.to_string()),
    };
    match serde_json::from_slice::<RemoteRelease>(&bytes) {
        Ok(release) => {
            store_cache_entry(
                cache,
                build_cached_feed(url_str, json_target, etag, Some(release.clone())),
            );
            FeedOutcome::Release(Some(release))
        }
        Err(err) => FeedOutcome::RetryNext(err.to_string()),
    }
}

fn map_remote_release(
    current: &Version,
    os_target: &str,
    json_target: &str,
    release: RemoteRelease,
) -> Result<Option<AvailableUpdate>, KernelError> {
    if release.version <= *current {
        return Ok(None);
    }
    let download_url = release
        .download_url(json_target)
        .map_err(|err| KernelError::plugin("updater_check", err.to_string()))?
        .to_string();
    let _ = release
        .signature(json_target)
        .map_err(|err| KernelError::plugin("updater_check", err.to_string()))?;
    let format = release
        .format(json_target)
        .map_err(|err| KernelError::plugin("updater_check", err.to_string()))?
        .to_string();
    Ok(Some(AvailableUpdate {
        current_version: current.to_string(),
        version: release.version.to_string(),
        pub_date: release.pub_date.map(|d| d.to_string()),
        notes: release.notes,
        target: os_target.to_owned(),
        format,
        download_url,
    }))
}

async fn check_update_with_cache(
    client: &reqwest::Client,
    cache: &Mutex<Option<CachedFeed>>,
    req: CheckUpdateReq,
) -> Result<CheckUpdateRes, KernelError> {
    let env = detect_environment();
    let urls = parse_endpoints(&req.endpoints)?;
    let version = parse_current_version(&env)?;
    let json_target = env
        .target
        .clone()
        .ok_or_else(|| KernelError::plugin("updater_init", "unsupported updater target"))?;
    let (os_target, arch) = split_target(&json_target)?;
    let timeout =
        Duration::from_secs(req.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS).clamp(3, 120));
    let version_str = version.to_string();
    let mut last_error: Option<String> = None;
    for raw_url in &urls {
        let resolved = resolve_endpoint_url(raw_url, &version_str, os_target, arch)?;
        match fetch_feed_endpoint(client, cache, &resolved, &json_target, timeout).await {
            FeedOutcome::Release(Some(release)) => {
                let update = map_remote_release(&version, os_target, &json_target, release)?;
                return Ok(CheckUpdateRes { env, update });
            }
            FeedOutcome::Release(None) => return Ok(CheckUpdateRes { env, update: None }),
            FeedOutcome::RetryNext(err) => last_error = Some(err),
        }
    }
    Err(KernelError::plugin(
        "updater_check",
        last_error.unwrap_or_else(|| "release not found".to_owned()),
    ))
}

#[cfg(test)]
async fn check_update_async(req: CheckUpdateReq) -> Result<CheckUpdateRes, KernelError> {
    let client = build_http_client();
    let cache = Mutex::new(None);
    check_update_with_cache(&client, &cache, req).await
}

async fn install_update_async(req: InstallUpdateReq) -> Result<InstallUpdateRes, KernelError> {
    let env = detect_environment();
    if !env.self_update_supported {
        let reason = env
            .managed_hint
            .unwrap_or_else(|| "Self-update is not supported for this installation.".to_owned());
        return Err(KernelError::plugin("self_update_unsupported", reason));
    }
    let pubkey = req.pubkey.trim().to_owned();
    if pubkey.is_empty() {
        return Err(KernelError::plugin(
            "missing_pubkey",
            "Refusing to install update without a configured signing public key.",
        ));
    }
    let urls = parse_endpoints(&req.endpoints)?;
    let version = parse_current_version(&env)?;
    let config = build_config(urls, pubkey);
    let installed_version = tokio::task::spawn_blocking(move || {
        let updater = UpdaterBuilder::new(version, config)
            .timeout(Duration::from_secs(120))
            .build()
            .map_err(|err| KernelError::plugin("updater_init", err.to_string()))?;
        let Some(update) = updater
            .check()
            .map_err(|err| KernelError::plugin("updater_check", err.to_string()))?
        else {
            return Err(KernelError::plugin("no_update", "Application is already up to date."));
        };
        let target_version = update.version.clone();
        update
            .download_and_install()
            .map_err(|err| KernelError::plugin("updater_install", err.to_string()))?;
        Ok::<String, KernelError>(target_version)
    })
    .await
    .map_err(|err| KernelError::plugin("updater_join", err.to_string()))??;
    if req.restart {
        schedule_relaunch();
    }
    let message = if req.restart {
        format!("Installed v{installed_version}. Restarting Nacho...")
    } else {
        format!("Installed v{installed_version}. Restart Nacho to use the new version.")
    };
    Ok(InstallUpdateRes {
        installed_version,
        restarted: req.restart,
        message,
    })
}

fn schedule_relaunch() {
    tokio::spawn(async {
        tokio::time::sleep(Duration::from_millis(RELAUNCH_DELAY_MS)).await;
        relaunch_current_app();
    });
}

fn relaunch_current_app() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(target_os = "macos")]
    {
        if let Ok(exe) = std::env::current_exe()
            && let Some(bundle) = macos_bundle_root(&exe)
        {
            let mut cmd = std::process::Command::new("open");
            cmd.arg("-n").arg(&bundle);
            if !args.is_empty() {
                cmd.arg("--args").args(&args);
            }
            if cmd.spawn().is_ok() {
                std::process::exit(0);
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(appimage) = std::env::var_os("APPIMAGE").filter(|v| !v.is_empty())
            && std::process::Command::new(appimage).args(&args).spawn().is_ok()
        {
            std::process::exit(0);
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && std::process::Command::new(exe).args(&args).spawn().is_ok()
    {
        std::process::exit(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::routing::get;
    use tokio::net::TcpListener;

    #[test]
    fn classifies_flatpak_appimage_macos_windows_and_disabled() {
        let flatpak = build_environment(
            "0.1.0".into(),
            Some("linux-x86_64".into()),
            InstallKind::Flatpak,
            false,
        );
        assert_eq!(flatpak.install_kind, InstallKind::Flatpak);
        assert!(!flatpak.self_update_supported);
        assert!(flatpak.managed_hint.as_deref().unwrap_or("").contains("Flatpak"));

        let appimage = build_environment(
            "0.1.0".into(),
            Some("linux-x86_64".into()),
            InstallKind::AppImage,
            false,
        );
        assert_eq!(appimage.install_kind, InstallKind::AppImage);
        assert!(appimage.self_update_supported);

        let mac = build_environment(
            "0.1.0".into(),
            Some("macos-aarch64".into()),
            InstallKind::MacOsApp,
            false,
        );
        assert_eq!(mac.install_kind, InstallKind::MacOsApp);
        assert!(mac.self_update_supported);

        let disabled = build_environment(
            "0.1.0".into(),
            Some("linux-x86_64".into()),
            InstallKind::AppImage,
            true,
        );
        assert!(!disabled.self_update_supported);
    }

    #[test]
    fn extracts_macos_bundle_root() {
        let path = Path::new("/Applications/Nacho.app/Contents/MacOS/nacho-gpui");
        assert_eq!(
            macos_bundle_root(path),
            Some(PathBuf::from("/Applications/Nacho.app"))
        );
        assert_eq!(macos_bundle_root(Path::new("/usr/local/bin/nacho")), None);
    }

    #[test]
    fn rejects_insecure_non_loopback_http_endpoints() {
        assert!(parse_endpoints(&["https://example.com/latest.json".into()]).is_ok());
        assert!(parse_endpoints(&["http://127.0.0.1:9999/latest.json".into()]).is_ok());
        assert!(parse_endpoints(&["http://[::1]:9999/latest.json".into()]).is_ok());
        assert!(parse_endpoints(&["http://example.com/latest.json".into()]).is_err());
    }

    #[tokio::test]
    async fn check_update_reads_static_manifest_from_local_server() {
        let Some(target) = cargo_packager_updater::target() else {
            return;
        };
        let format = if cfg!(target_os = "macos") {
            "app"
        } else if cfg!(windows) {
            "nsis"
        } else {
            "appimage"
        };
        let manifest = serde_json::json!({
            "version": "9.9.9",
            "pub_date": "2026-12-11T15:00:00Z",
            "notes": "Test release notes",
            "platforms": {
                target.clone(): {
                    "url": "https://example.com/Nacho_9.9.9.AppImage",
                    "signature": "dGVzdA==",
                    "format": format
                }
            }
        });
        let body = manifest.to_string();
        let app = Router::new().route("/latest.json", get(move || {
            let body = body.clone();
            async move { body }
        }));
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let res = check_update_async(CheckUpdateReq {
            endpoints: vec![format!("http://{addr}/latest.json")],
            pubkey: String::new(),
            timeout_secs: Some(5),
        })
        .await
        .expect("check update");
        handle.abort();
        let update = res.update.expect("expected update");
        assert_eq!(update.version, "9.9.9");
        assert_eq!(update.notes.as_deref(), Some("Test release notes"));
    }

    fn test_manifest(target: &str, version: &str) -> String {
        let format = if cfg!(target_os = "macos") {
            "app"
        } else if cfg!(windows) {
            "nsis"
        } else {
            "appimage"
        };
        serde_json::json!({
            "version": version,
            "pub_date": "2026-12-11T15:00:00Z",
            "notes": format!("Release {version}"),
            "platforms": {
                target: {
                    "url": format!("https://example.com/Nacho_{version}.AppImage"),
                    "signature": "dGVzdA==",
                    "format": format
                }
            }
        })
        .to_string()
    }

    async fn spawn_etag_feed(
        body: String,
        etag: &'static str,
    ) -> (
        std::net::SocketAddr,
        std::sync::Arc<Mutex<Vec<Option<String>>>>,
        tokio::task::JoinHandle<()>,
    ) {
        let seen = std::sync::Arc::new(Mutex::new(Vec::<Option<String>>::new()));
        let seen_ref = seen.clone();
        let app = Router::new().route(
            "/latest.json",
            get(move |headers: axum::http::HeaderMap| {
                let seen_ref = seen_ref.clone();
                let body = body.clone();
                async move {
                    let inm = headers
                        .get(axum::http::header::IF_NONE_MATCH)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    seen_ref.lock().unwrap().push(inm.clone());
                    if inm.as_deref() == Some(etag) {
                        return (
                            axum::http::StatusCode::NOT_MODIFIED,
                            [(axum::http::header::ETAG, etag)],
                            String::new(),
                        );
                    }
                    (
                        axum::http::StatusCode::OK,
                        [(axum::http::header::ETAG, etag)],
                        body,
                    )
                }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (addr, seen, handle)
    }

    #[tokio::test]
    async fn check_update_caches_etag_reuses_304_and_invalidates_on_url_change() {
        let Some(target) = cargo_packager_updater::target() else {
            return;
        };
        let (addr1, seen1, h1) = spawn_etag_feed(test_manifest(&target, "9.9.9"), "\"v999\"").await;
        let (addr2, seen2, h2) =
            spawn_etag_feed(test_manifest(&target, "10.0.0"), "\"v1000\"").await;
        let plugin = LocalAppUpdatePlugin::new();
        let req1 = CheckUpdateReq {
            endpoints: vec![format!("http://{addr1}/latest.json")],
            pubkey: String::new(),
            timeout_secs: Some(5),
        };
        let first = check_update_with_cache(&plugin.client, &plugin.cache, req1.clone())
            .await
            .expect("first check");
        let second = check_update_with_cache(&plugin.client, &plugin.cache, req1)
            .await
            .expect("second check");
        assert_eq!(first.update.as_ref().unwrap().version, "9.9.9");
        assert_eq!(second.update.as_ref().unwrap().version, "9.9.9");
        assert_eq!(
            *seen1.lock().unwrap(),
            vec![None, Some("\"v999\"".to_owned())]
        );

        let third = check_update_with_cache(
            &plugin.client,
            &plugin.cache,
            CheckUpdateReq {
                endpoints: vec![format!("http://{addr2}/latest.json")],
                pubkey: String::new(),
                timeout_secs: Some(5),
            },
        )
        .await
        .expect("url change check");
        assert_eq!(third.update.as_ref().unwrap().version, "10.0.0");
        assert_eq!(*seen2.lock().unwrap(), vec![None]);
        h1.abort();
        h2.abort();
    }

    #[tokio::test]
    async fn check_update_rejects_unsolicited_304_without_cached_feed() {
        let Some(_) = cargo_packager_updater::target() else {
            return;
        };
        let app = Router::new().route(
            "/latest.json",
            get(|| async { axum::http::StatusCode::NOT_MODIFIED }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let plugin = LocalAppUpdatePlugin::new();
        let err = check_update_with_cache(
            &plugin.client,
            &plugin.cache,
            CheckUpdateReq {
                endpoints: vec![format!("http://{addr}/latest.json")],
                pubkey: String::new(),
                timeout_secs: Some(5),
            },
        )
        .await
        .expect_err("unsolicited 304 must fail");
        handle.abort();
        assert!(err.to_string().contains("304"));
    }
}
