use super::*;
use crate::cli::{self, Command};

#[test]
fn deployment_requires_a_compatible_stable_cf_version() {
    for version in ["1.2.0", "1.2.1", "1.3.0\n", "1.10.0+build.2"] {
        let mut output = shell_ok(version);
        output["stderr"] = json!("CLI banner");
        let host = with_shell(vec![output, shell_ok("deployed")]);
        block_on(cli::run(&host, "", Command::Deploy(""))).unwrap();
        assert!(
            host.shell_requests()[1]
                .command
                .ends_with("cf deploy --prebuilt")
        );
    }
    for version in [
        "",
        "1.1.99",
        "2.0.0",
        "1.3.0-beta.1",
        "1.2",
        "1.02.0",
        "1.3.0\nother",
    ] {
        let host = with_shell(vec![shell_ok(version)]);
        let error = block_on(cli::run(&host, "", Command::Deploy(""))).unwrap_err();
        assert_eq!(error.code, "cloudflare_version", "{version}");
        assert_eq!(host.shell_requests().len(), 1);
    }
}

#[test]
fn a_failed_version_probe_is_not_a_missing_cli() {
    let mut failure = shell_ok("1.3.0");
    failure["exit_code"] = json!(1);
    let host = with_shell(vec![failure]);
    let error = block_on(cli::run(&host, "", Command::Deploy(""))).unwrap_err();
    assert_eq!(error.code, "cloudflare_version");
    assert_eq!(host.shell_requests().len(), 1);
}

#[test]
fn only_the_worker_not_found_api_error_allows_a_new_deployment() {
    for (code, expected) in [(10007, "NewAccount"), (7003, "Error")] {
        let mut failure = shell_ok("");
        failure["exit_code"] = json!(1);
        let error = json!({"error":{"kind":"api","status":404,"errors":[{"code":code}]}});
        failure["stderr"] = json!(format!("CLI banner\n{error}\n"));
        let host = with_shell(vec![identity_response(), failure]);
        let status = dispatch(&host, "check_account", json!({})).unwrap();
        assert_eq!(status["status"], expected, "{status}");
    }
}

const VERSION: &str = "023e105f-2a42-4f8b-a1c1-73f6a2a30c0f";

fn worker() -> Value {
    json!({"name":"nacho-host-cf","subdomain":{"enabled":true,"url":worker_url()}})
}

fn deployments(versions: Value) -> Value {
    shell_ok(&json!({"deployments":[{"versions":versions}]}).to_string())
}

#[test]
fn discovery_checks_the_version_serving_traffic_with_the_selected_account() {
    let host = with_shell(vec![
        identity_response(),
        shell_ok(&worker().to_string()),
        deployments(json!([{"version_id":VERSION,"percentage":100}])),
        shell_ok(
            &json!({"id":VERSION,"bindings":[
                {"name":"NACHO_SESSION","class_name":"NachoSessionDo"},
                {"name":"NACHO_STORAGE","bucket_name":"nacho-storage"}
            ]})
            .to_string(),
        ),
    ]);
    *host.http.lock().unwrap() = Some(json!({
        "status":400,"headers":{},"body":r#"{"error":"invalid_request"}"#
    }));
    let config = block_on(crate::account::probe_existing(&host)).unwrap();
    assert_eq!(config.worker_url, worker_url());
    assert_eq!(config.r2, Some(true));
    let calls = host.shell_requests();
    assert!(
        calls[2]
            .command
            .ends_with("cf workers deployments list --worker nacho-host-cf --per-page 1")
    );
    assert!(
        calls[3]
            .command
            .ends_with(r#"cf workers versions get "$id" --worker nacho-host-cf"#)
    );
    assert_eq!(
        calls[3].stdin,
        Some(format!("{}\n{VERSION}\n", "a".repeat(32)))
    );
}

#[test]
fn discovery_rejects_unverified_metadata_before_contacting_a_worker() {
    let active = deployments(json!([{"version_id":VERSION,"percentage":100}]));
    let mut disabled = worker();
    disabled["subdomain"]["enabled"] = json!(false);
    let mut conflict = worker();
    conflict["url"] = json!(worker_url().replace("acct", "other"));
    let split = deployments(json!([
        {"version_id":VERSION,"percentage":50},{"version_id":"other","percentage":50}
    ]));
    for (details, deployment, version, count) in [
        (disabled, active.clone(), json!({}), 2),
        (conflict, active.clone(), json!({}), 2),
        (worker(), split, json!({}), 3),
        (
            worker(),
            deployments(json!([{"version_id":"latest","percentage":100}])),
            json!({}),
            3,
        ),
        (
            worker(),
            active.clone(),
            json!({"id":VERSION,"bindings":[]}),
            4,
        ),
        (
            worker(),
            active,
            json!({"id":"other","bindings":[
                {"name":"NACHO_SESSION","class_name":"NachoSessionDo"}
            ]}),
            4,
        ),
    ] {
        let host = with_shell(vec![
            identity_response(),
            shell_ok(&details.to_string()),
            deployment,
            shell_ok(&version.to_string()),
        ]);
        let status = dispatch(&host, "check_account", json!({})).unwrap();
        assert_eq!(status["kind"], "foreign_worker", "{status}");
        assert_eq!(host.shell_requests().len(), count);
        assert!(host.http_requests().is_empty());
    }
}
