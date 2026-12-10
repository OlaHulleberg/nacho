use super::*;
use crate::auth;

fn cf_oauth_url() -> String {
    [
        "https:",
        "/",
        "/dash.cloudflare.com/oauth2/auth?client_id=abc&state=st1",
    ]
    .concat()
}

fn local_callback(host: &str, query: &str) -> String {
    ["http:", "/", "/", host, "/oauth/callback?", query].concat()
}

#[test]
fn extracts_valid_cloudflare_oauth_url_and_rejects_untrusted_hosts() {
    let url = cf_oauth_url();
    let sample = format!("Opening a link in your default browser: <{url}>.");
    assert_eq!(auth::extract_cloudflare_auth_url(&sample), Some(url));

    let bad_http = ["http:", "/", "/dash.cloudflare.com/oauth2/auth?x=1"].concat();
    assert_eq!(auth::extract_cloudflare_auth_url(&bad_http), None);

    let bad_host = ["https:", "/", "/evil.example.com/oauth2/auth?x=1"].concat();
    assert_eq!(auth::extract_cloudflare_auth_url(&bad_host), None);
}

#[test]
fn parses_valid_loopback_callback_urls_and_rejects_ssrf_or_missing_code() {
    let full = local_callback("localhost:8976", "code=abc123&state=st_9#frag");
    assert_eq!(
        auth::parse_callback_query(&full).expect("localhost"),
        "code=abc123&state=st_9"
    );

    let ip = local_callback("127.0.0.1:8976", "code=xyz&state=s1");
    assert_eq!(
        auth::parse_callback_query(&ip).expect("127.0.0.1"),
        "code=xyz&state=s1"
    );

    assert_eq!(
        auth::parse_callback_query("?code=raw1&state=s2").expect("raw query"),
        "code=raw1&state=s2"
    );

    let evil = ["http:", "/", "/evil.com/oauth/callback?code=abc"].concat();
    assert!(auth::parse_callback_query(&evil).is_err());
    assert!(auth::parse_callback_query("   ").is_err());
    assert!(auth::parse_callback_query("state=only").is_err());
}

#[test]
fn submit_auth_callback_forwards_to_local_wrangler_listener() {
    let host = with_http(json!({ "ok": true }));
    let pasted = local_callback("localhost:8976", "code=cf_code_1&state=cf_state_1");
    let res: UiActionRes = decode(
        dispatch(
            &host,
            "submit_auth_callback",
            json!({
                "fields": {
                    auth::CALLBACK_FIELD_ID: pasted
                }
            }),
        )
        .expect("submit"),
    )
    .expect("ui res");
    assert!(res.ok);
    let reqs = host.http_requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0]["method"], "GET");
    assert_eq!(
        reqs[0]["url"],
        local_callback("127.0.0.1:8976", "code=cf_code_1&state=cf_state_1")
    );
}

#[test]
fn submit_auth_callback_re_renders_auth_prompt_on_error() {
    let host = FakeHost::default();
    let url = cf_oauth_url();
    let res = block_on(api::submit_auth_callback_with_url(
        &host,
        &json!({ "fields": { auth::CALLBACK_FIELD_ID: "not-a-valid-code" } }),
        Some(url.clone()),
    ))
    .expect("submit");
    assert!(!res.ok);
    let prompt = host
        .last_registered()
        .target
        .auth_prompt
        .expect("auth prompt");
    assert_eq!(prompt.auth_url, url);
    assert!(prompt.error.is_some());
}

#[test]
fn cancel_auth_clears_auth_prompt_and_resets_readiness() {
    let host = FakeHost::default();
    let res: UiActionRes =
        decode(dispatch(&host, "cancel_auth", Value::Null).expect("cancel")).expect("ui res");
    assert!(res.ok);
    let target = host.last_registered().target;
    assert_eq!(target.readiness, RuntimeReadiness::NeedsAuth);
    assert!(target.auth_prompt.is_none());
}

#[cfg(unix)]
#[test]
fn wrangler_shell_command_falls_back_to_bunx_and_reports_missing_runners() {
    use std::os::unix::fs::PermissionsExt as _;
    use std::process::Command;

    let base = std::env::temp_dir().join(format!("nacho-cf-wrangler-{}", std::process::id()));
    let bin = base.join(".bun").join("bin");
    std::fs::create_dir_all(&bin).expect("mkdir");
    let bunx = bin.join("bunx");
    std::fs::write(&bunx, "#!/bin/sh\nprintf 'via-bunx:%s\\n' \"$*\"\n").expect("write bunx");
    std::fs::set_permissions(&bunx, std::fs::Permissions::from_mode(0o755)).expect("chmod");

    let cmd = crate::provision::wrangler_shell_command("whoami", true);
    let ok_out = Command::new("/bin/sh")
        .arg("-c")
        .arg(&cmd)
        .env("HOME", &base)
        .env("PATH", "")
        .output()
        .expect("run sh");
    assert!(ok_out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&ok_out.stdout).trim(),
        "via-bunx:wrangler whoami"
    );

    let empty_home = base.join("empty-home");
    std::fs::create_dir_all(&empty_home).expect("mkdir empty");
    let miss_out = Command::new("/bin/sh")
        .arg("-c")
        .arg(&cmd)
        .env("HOME", &empty_home)
        .env("PATH", "")
        .output()
        .expect("run sh missing");
    assert_eq!(miss_out.status.code(), Some(127));
    assert!(
        String::from_utf8_lossy(&miss_out.stderr).contains("Wrangler CLI not found")
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn finds_worker_dir_from_executable_ancestors() {
    let base = std::env::temp_dir().join(format!("nacho-cf-worker-{}", std::process::id()));
    let worker = base
        .join("plugins")
        .join("runtime-cloudflare")
        .join("worker");
    let exe = base
        .join("crates")
        .join("nacho-gpui")
        .join("target")
        .join("release")
        .join("nacho-gpui");
    std::fs::create_dir_all(&worker).expect("mkdir worker");
    std::fs::write(worker.join("wrangler.toml"), "name = \"test\"\n").expect("write toml");
    assert_eq!(
        crate::provision::find_worker_dir_from_ancestors(&exe),
        Some(worker.to_string_lossy().into_owned())
    );
    let _ = std::fs::remove_dir_all(&base);
}
