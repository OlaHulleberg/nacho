use super::*;
use crate::cf_auth_store;
use crate::deploy::{
    self, BundleModuleSpec, DownloadedBundle, DownloadedModule, WorkerBundleManifest,
};
use crate::wrangler_config::{
    self, CfEnv, WranglerConfigLocation, format_iso8601_utc, is_expiration_time_expired,
    parse_iso8601_utc_secs, parse_shell_env_output, split_parent_and_name,
    wrangler_config_candidates,
};

fn future_toml(token: &str, refresh: Option<&str>) -> String {
    let mut out = format!(
        "oauth_token = \"{token}\"\nexpiration_time = \"2099-01-01T00:00:00.000Z\"\n"
    );
    if let Some(rt) = refresh {
        out.push_str(&format!("refresh_token = \"{rt}\"\n"));
    }
    out
}

fn expired_toml(token: &str, refresh: Option<&str>) -> String {
    let mut out = format!(
        "oauth_token = \"{token}\"\nexpiration_time = \"2020-01-01T00:00:00.000Z\"\n"
    );
    if let Some(rt) = refresh {
        out.push_str(&format!("refresh_token = \"{rt}\"\n"));
    }
    out
}

fn minimal_bundle() -> DownloadedBundle {
    DownloadedBundle {
        manifest: WorkerBundleManifest {
            worker_api: crate::provision::REQUIRED_WORKER_API,
            main_module: "entry.mjs".to_owned(),
            compatibility_date: "2026-11-01".to_owned(),
            compatibility_flags: vec!["nodejs_compat".to_owned()],
            modules: vec![
                BundleModuleSpec {
                    name: "entry.mjs".to_owned(),
                    asset: "entry.mjs".to_owned(),
                    content_type: "application/javascript+module".to_owned(),
                },
                BundleModuleSpec {
                    name: "build/index_bg.wasm".to_owned(),
                    asset: "index_bg.wasm".to_owned(),
                    content_type: "application/wasm".to_owned(),
                },
            ],
        },
        modules: vec![
            DownloadedModule {
                name: "entry.mjs".to_owned(),
                content_type: "application/javascript+module".to_owned(),
                is_binary: false,
                content: "export default {};".to_owned(),
            },
            DownloadedModule {
                name: "build/index_bg.wasm".to_owned(),
                content_type: "application/wasm".to_owned(),
                is_binary: true,
                content: "AGFzbQEAAAAB".to_owned(),
            },
        ],
    }
}

#[test]
fn resolves_api_tokens_via_service_env_without_shell() {
    let host = FakeHost::default();
    host.set_env("CLOUDFLARE_API_TOKEN", "cf-tok-primary");
    host.set_env("CLOUDFLARE_ACCOUNT_ID", "acct-env-1");
    let creds = block_on(cf_auth_store::load_credentials(&host)).expect("env creds");
    assert_eq!(creds.token, "cf-tok-primary");
    assert_eq!(creds.account_id.as_deref(), Some("acct-env-1"));
    assert!(host.shell_requests().is_empty());

    let cf_alias = FakeHost::default();
    cf_alias.set_env("CF_API_TOKEN", "cf-tok-alias");
    let alias_creds = block_on(cf_auth_store::load_credentials(&cf_alias)).expect("alias creds");
    assert_eq!(alias_creds.token, "cf-tok-alias");
    assert!(cf_alias.shell_requests().is_empty());
}

#[test]
fn discovers_wrangler_config_on_macos_linux_and_windows_paths() {
    let macos = FakeHost::default();
    macos.set_env("HOME", "/Users/alice");
    macos.set_fs_file(
        "/Users/alice",
        "Library/Preferences/.wrangler/config/default.toml",
        &future_toml("tok-macos", Some("rt-mac")),
    );
    let mac_creds = block_on(cf_auth_store::load_credentials(&macos)).expect("macos creds");
    assert_eq!(mac_creds.token, "tok-macos");
    assert_eq!(
        mac_creds.config_location,
        Some(WranglerConfigLocation {
            root: "/Users/alice".to_owned(),
            rel_path: "Library/Preferences/.wrangler/config/default.toml".to_owned(),
        })
    );
    assert!(macos.shell_requests().is_empty());

    let linux_xdg = FakeHost::default();
    linux_xdg.set_env("XDG_CONFIG_HOME", "/home/bob/.xdg");
    linux_xdg.set_fs_file(
        "/home/bob/.xdg",
        ".wrangler/config/default.toml",
        &future_toml("tok-xdg", None),
    );
    let xdg_creds = block_on(cf_auth_store::load_credentials(&linux_xdg)).expect("xdg creds");
    assert_eq!(xdg_creds.token, "tok-xdg");
    assert!(linux_xdg.shell_requests().is_empty());

    let linux_home = FakeHost::default();
    linux_home.set_env("HOME", "/home/carol");
    linux_home.set_fs_file(
        "/home/carol",
        ".config/.wrangler/config/default.toml",
        &future_toml("tok-linux", None),
    );
    let home_creds = block_on(cf_auth_store::load_credentials(&linux_home)).expect("linux creds");
    assert_eq!(home_creds.token, "tok-linux");
    assert!(linux_home.shell_requests().is_empty());
}

#[test]
fn discovers_wrangler_config_on_windows_and_wrangler_home_paths() {
    let win_appdata = FakeHost::default();
    win_appdata.set_env("APPDATA", r"C:\Users\dan\AppData\Roaming");
    win_appdata.set_fs_file(
        r"C:\Users\dan\AppData\Roaming",
        "xdg.config/.wrangler/config/default.toml",
        &future_toml("tok-win-appdata", None),
    );
    let appdata_creds =
        block_on(cf_auth_store::load_credentials(&win_appdata)).expect("windows appdata creds");
    assert_eq!(appdata_creds.token, "tok-win-appdata");
    assert!(win_appdata.shell_requests().is_empty());

    let win_profile = FakeHost::default();
    win_profile.set_env("USERPROFILE", r"C:\Users\erin");
    win_profile.set_fs_file(
        r"C:\Users\erin",
        ".config/.wrangler/config/default.toml",
        &future_toml("tok-win-profile", None),
    );
    let profile_creds =
        block_on(cf_auth_store::load_credentials(&win_profile)).expect("windows profile creds");
    assert_eq!(profile_creds.token, "tok-win-profile");

    let custom = FakeHost::default();
    custom.set_env("WRANGLER_HOME", "/opt/wrangler/");
    custom.set_fs_file(
        "/opt/wrangler",
        "config/default.toml",
        &future_toml("tok-whome", None),
    );
    let whome_creds =
        block_on(cf_auth_store::load_credentials(&custom)).expect("wrangler home creds");
    assert_eq!(whome_creds.token, "tok-whome");
}

#[test]
fn prefers_unexpired_candidate_over_earlier_expired_config() {
    let host = FakeHost::default();
    host.set_env("HOME", "/Users/alice");
    host.set_fs_file(
        "/Users/alice",
        ".config/.wrangler/config/default.toml",
        &expired_toml("tok-old", Some("rt-old")),
    );
    host.set_fs_file(
        "/Users/alice",
        "Library/Preferences/.wrangler/config/default.toml",
        &future_toml("tok-fresh-mac", Some("rt-mac")),
    );
    let creds = block_on(cf_auth_store::load_credentials(&host)).expect("fresh creds");
    assert_eq!(creds.token, "tok-fresh-mac");
    assert!(host.shell_requests().is_empty());
}

fn seed_outdated_config(host: &FakeHost) {
    host.store
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            ("runtime_cf".to_owned(), "config".to_owned()),
            serde_json::to_value(CloudflareConfig {
                account: "acct".to_owned(),
                worker_url: worker_url(),
                api_token: Some("tok-worker".to_owned()),
                worker_api: 4,
            })
            .expect("cfg"),
        );
}

#[test]
fn falls_back_to_shell_env_probe_when_service_env_returns_none() {
    let host = FakeHost::default();
    seed_outdated_config(&host);
    host.set_fs_file(
        "/Users/ola",
        "Library/Preferences/.wrangler/config/default.toml",
        &future_toml("tok-from-legacy-host", Some("rt-1")),
    );
    *host
        .shell_responses
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = vec![shell_ok(
        "welcome banner\nNACHO_ENV_HOME=/Users/ola\nNACHO_ENV_CLOUDFLARE_ACCOUNT_ID=acct-77\n",
    )]
    .into();
    let manifest = json!({
        "worker_api": 5,
        "main_module": "entry.mjs",
        "compatibility_date": "2026-11-01",
        "compatibility_flags": ["nodejs_compat"],
        "modules": [
            { "name": "entry.mjs", "asset": "entry.mjs", "content_type": "application/javascript+module" }
        ]
    });
    *host
        .http_responses
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = vec![
        json!({ "status": 200, "headers": {}, "body": manifest.to_string() }),
        json!({ "status": 200, "headers": {}, "body": "export default {};" }),
        json!({ "status": 200, "headers": {}, "body": "{\"success\":true,\"result\":[{\"id\":\"acct-77\",\"name\":\"Ola\"}]}" }),
        json!({ "status": 200, "headers": {}, "body": "{\"success\":true,\"result\":{\"bindings\":[]}}" }),
        json!({ "status": 200, "headers": {}, "body": "{\"success\":true,\"result\":{\"id\":\"nacho-host-cf\"}}" }),
        json!({ "status": 200, "headers": {}, "body": "{\"success\":true,\"result\":{\"subdomain\":\"ola\"}}" }),
    ]
    .into();

    let res = ui_action(&host, "update_worker");
    assert!(res.ok, "unexpected failure: {:?}", res.message);
    let updated = host.config().expect("updated config");
    assert_eq!(updated.worker_url, "https://nacho-host-cf.ola.workers.dev");
    assert_eq!(updated.worker_api, crate::provision::REQUIRED_WORKER_API);
    let upload = host
        .http_requests()
        .into_iter()
        .find(|r| r["method"] == "PUT" && r.get("parts").is_some())
        .expect("multipart upload");
    assert_eq!(
        upload["headers"]["authorization"],
        "Bearer tok-from-legacy-host"
    );
}

#[test]
fn expired_oauth_token_refreshes_via_http_and_persists_to_fs_local() {
    let host = FakeHost::default();
    host.set_env("HOME", "/Users/alice");
    host.set_fs_file(
        "/Users/alice",
        "Library/Preferences/.wrangler/config/default.toml",
        &expired_toml("tok-expired", Some("rt-old")),
    );
    *host
        .http_responses
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = vec![json!({
        "status": 200,
        "headers": {},
        "body": "{\"access_token\":\"tok-refreshed\",\"refresh_token\":\"rt-rotated\",\"expires_in\":3600}"
    })]
    .into();

    let creds = block_on(cf_auth_store::load_credentials(&host)).expect("refreshed creds");
    assert_eq!(creds.token, "tok-refreshed");
    assert_eq!(creds.refresh_token.as_deref(), Some("rt-rotated"));
    assert!(host.shell_requests().is_empty());

    let persisted = host
        .read_fs_file(
            "/Users/alice",
            "Library/Preferences/.wrangler/config/default.toml",
        )
        .expect("persisted file");
    assert!(persisted.contains("oauth_token = \"tok-refreshed\""));
    assert!(persisted.contains("refresh_token = \"rt-rotated\""));
    assert!(!persisted.contains("2020-01-01T00:00:00.000Z"));
}

#[test]
fn expired_oauth_token_falls_back_to_wrangler_whoami_refresh() {
    let host = FakeHost::default();
    host.set_env("HOME", "/Users/alice");
    host.set_fs_file(
        "/Users/alice",
        "Library/Preferences/.wrangler/config/default.toml",
        &expired_toml("tok-stale", None),
    );
    *host
        .shell_responses
        .lock()
        .unwrap_or_else(|e| e.into_inner()) =
        vec![shell_ok("You are logged in with an OAuth Token.")].into();
    *host
        .fs_writes_on_shell
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = vec![(
        (
            "/Users/alice".to_owned(),
            "Library/Preferences/.wrangler/config/default.toml".to_owned(),
        ),
        future_toml("tok-from-whoami", Some("rt-whoami")),
    )]
    .into();

    let creds = block_on(cf_auth_store::load_credentials(&host)).expect("whoami refreshed");
    assert_eq!(creds.token, "tok-from-whoami");
    assert_eq!(creds.refresh_token.as_deref(), Some("rt-whoami"));
    let shells = host.shell_requests();
    assert_eq!(shells.len(), 1);
    assert!(shells[0].command.contains("wrangler whoami"));
}

#[test]
fn api_401_retries_after_wrangler_whoami_refresh_when_oauth_http_fails() {
    let host = FakeHost::default();
    let bundle = minimal_bundle();
    let loc = WranglerConfigLocation {
        root: "/home/dev".to_owned(),
        rel_path: ".config/.wrangler/config/default.toml".to_owned(),
    };
    host.set_fs_file(&loc.root, &loc.rel_path, &future_toml("tok-revoked", Some("rt-bad")));
    *host
        .shell_responses
        .lock()
        .unwrap_or_else(|e| e.into_inner()) =
        vec![shell_ok("You are logged in with an OAuth Token.")].into();
    *host
        .fs_writes_on_shell
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = vec![(
        (loc.root.clone(), loc.rel_path.clone()),
        future_toml("tok-fresh-cli", Some("rt-cli")),
    )]
    .into();
    *host
        .http_responses
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = vec![
        json!({ "status": 401, "headers": {}, "body": "{\"success\":false,\"errors\":[{\"code\":10000,\"message\":\"Authentication error\"}]}" }),
        json!({ "status": 400, "headers": {}, "body": "{\"error\":\"invalid_grant\"}" }),
        json!({ "status": 200, "headers": {}, "body": "{\"success\":true,\"result\":[{\"id\":\"acct-2\",\"name\":\"Dev\"}]}" }),
        json!({ "status": 200, "headers": {}, "body": "{\"success\":true,\"result\":{\"bindings\":[]}}" }),
        json!({ "status": 200, "headers": {}, "body": "{\"success\":true,\"result\":{\"id\":\"nacho-host-cf\"}}" }),
        json!({ "status": 200, "headers": {}, "body": "{\"success\":true,\"result\":{\"subdomain\":\"dev\"}}" }),
    ]
    .into();

    let creds = cf_auth_store::CfCredentials {
        token: "tok-revoked".to_owned(),
        refresh_token: Some("rt-bad".to_owned()),
        expiration_time: None,
        account_id: None,
        config_location: Some(loc),
    };
    let url = block_on(deploy::update_via_api_with_creds(
        &host,
        creds,
        &bundle,
        &worker_url(),
    ))
    .expect("update after whoami refresh");
    assert_eq!(url, "https://nacho-host-cf.dev.workers.dev");
    let upload = host
        .http_requests()
        .into_iter()
        .find(|r| r["method"] == "PUT" && r.get("parts").is_some())
        .expect("multipart upload");
    assert_eq!(upload["headers"]["authorization"], "Bearer tok-fresh-cli");
}

#[test]
fn parses_iso8601_timestamps_and_expiry() {
    assert_eq!(parse_iso8601_utc_secs("1970-01-01T00:00:00Z"), Some(0));
    let sample = parse_iso8601_utc_secs("2026-12-12T15:30:00.000Z").expect("valid ts");
    assert_eq!(format_iso8601_utc(sample as u64), "2026-12-12T15:30:00.000Z");
    assert_eq!(
        parse_iso8601_utc_secs("2026-12-12T16:30:00+01:00"),
        Some(sample)
    );
    assert!(is_expiration_time_expired(
        Some("2026-12-12T15:30:00Z"),
        sample - 30
    ));
    assert!(!is_expiration_time_expired(
        Some("2026-12-12T15:30:00Z"),
        sample - 120
    ));
}

#[test]
fn splits_windows_and_unix_wrangler_paths() {
    let win = split_parent_and_name(r"C:\Users\ola\.wrangler\default.toml").expect("win split");
    assert_eq!(win.root, r"C:\Users\ola\.wrangler");
    assert_eq!(win.rel_path, "default.toml");
    let root_win = split_parent_and_name(r"C:\default.toml").expect("win drive root");
    assert_eq!(root_win.root, r"C:\");
    assert_eq!(root_win.rel_path, "default.toml");

    let env = parse_shell_env_output(
        "noise\nNACHO_ENV_CF_API_TOKEN=tok-a\nNACHO_ENV_HOME=/home/u\n",
    );
    assert_eq!(env.api_token.as_deref(), Some("tok-a"));
    assert_eq!(env.home.as_deref(), Some("/home/u"));

    let paths = wrangler_config_candidates(&CfEnv {
        home: Some("/Users/u/".to_owned()),
        appdata: Some(r"C:\Users\u\AppData\Roaming\".to_owned()),
        userprofile: Some(r"C:\Users\u".to_owned()),
        ..CfEnv::default()
    });
    assert!(paths.iter().any(|p| p.rel_path == "Library/Preferences/.wrangler/config/default.toml"));
    assert!(paths.iter().any(|p| p.rel_path == "xdg.config/.wrangler/config/default.toml"));
    assert!(
        paths
            .iter()
            .any(|p| p.root == r"C:\Users\u" && p.rel_path == ".config/.wrangler/config/default.toml")
    );
    assert_eq!(
        wrangler_config::extract_toml_string("oauth_token = \"tok\" # note", "oauth_token")
            .as_deref(),
        Some("tok")
    );
}

#[test]
fn stages_and_cleans_prebuilt_bundle_via_host_services_and_rejects_unsafe_paths() {
    let host = FakeHost::default();
    let bundle = minimal_bundle();
    *host
        .shell_responses
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = vec![
        shell_ok("/tmp/nacho-cf-worker-bundle.abc123\n"),
        shell_ok(""),
        shell_ok(""),
    ]
    .into();

    let dir = block_on(deploy::stage_prebuilt_bundle_via_host(&host, &bundle)).expect("stage");
    assert_eq!(dir, "/tmp/nacho-cf-worker-bundle.abc123");
    assert_eq!(
        host.read_fs_file(&dir, "entry.mjs").as_deref(),
        Some("export default {};")
    );
    assert!(
        host.read_fs_file(&dir, "wrangler.toml")
            .expect("wrangler.toml")
            .contains("main = \"entry.mjs\"")
    );
    assert!(host.read_fs_file(&dir, "wrangler.isolate.toml").is_some());
    let shells = host.shell_requests();
    assert_eq!(shells[1].stdin.as_deref(), Some("AGFzbQEAAAAB"));
    assert!(shells[1].command.contains("build/index_bg.wasm"));

    block_on(deploy::cleanup_staged_bundle_via_host(&host, &dir));
    assert!(host.shell_requests()[2].command.contains("rm -rf"));

    let bad_host = FakeHost::default();
    *bad_host
        .shell_responses
        .lock()
        .unwrap_or_else(|e| e.into_inner()) =
        vec![shell_ok("/tmp/nacho-cf-bad\n"), shell_ok("")].into();
    let mut bad = minimal_bundle();
    bad.modules[0].name = "a;rm -rf /.mjs".to_owned();
    let err = block_on(deploy::stage_prebuilt_bundle_via_host(&bad_host, &bad))
        .expect_err("reject shell metachars");
    assert!(err.message.contains("Invalid module path"));
}
