use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use nacho_contracts::acp_remote::{
    AcpAuthState, AcpHarnessProfile, AcpHarnessUpdateSpec, AcpProxyAuthStatusReq,
    AcpProxyInstallReq, AcpProxyVersionsCheckReq,
};

use super::{ProxyState, mock_integration_harness, sample_req};
use crate::readiness::{ensure_cli_installed_with, verify};

struct Fixture {
    dir: PathBuf,
    harness: AcpHarnessProfile,
    state: ProxyState,
}

impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(crate::state::random_hex_secret().unwrap());
        fs::create_dir(&dir).unwrap();
        let binary = dir.join("fixture-cli");
        fs::write(
            &binary,
            "#!/bin/sh\ntest \"$1\" = --version || exit 9\necho 'fixture v1.4.2'\n",
        )
        .unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
        let replacement = dir.join("replacement");
        fs::write(
            &replacement,
            r#"#!/bin/sh
case "$1" in
    --version) echo "2.0.1" ;;
    status) echo '{"loggedIn":true}' ;;
    *) exec python3 "$@" ;;
esac
"#,
        )
        .unwrap();
        fs::set_permissions(&replacement, fs::Permissions::from_mode(0o755)).unwrap();
        let mut harness =
            mock_integration_harness("fixture", include_str!("../../tests/integration_daemon.py"));
        harness.command = "fixture-cli".into();
        harness.launch.extra_path_dirs = vec![dir.to_string_lossy().into_owned()];
        harness.auth.as_mut().unwrap().install_command = Some(format!(
            "cd '{}' && echo install >> count && mv replacement fixture-cli",
            dir.display()
        ));
        harness.update = Some(AcpHarnessUpdateSpec {
            min_major_version: Some(2),
            ..Default::default()
        });
        Self {
            dir,
            harness,
            state: ProxyState::try_new(None, 300, false).unwrap(),
        }
    }

    fn assert_one_install(&self) {
        assert_eq!(
            fs::read_to_string(self.dir.join("count")).unwrap(),
            "install\n"
        );
    }

    fn versions(&self) -> AcpProxyVersionsCheckReq {
        AcpProxyVersionsCheckReq {
            harnesses: vec![self.harness.clone()],
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn minimum_uses_the_cli_version_parser() {
    for version in ["1.2.3", "v1.2.3", "fixture 1.2.3-beta.2"] {
        assert!(verify(Some(version), 2).is_err());
    }
    assert!(verify(Some("fixture v2.0.0"), 2).is_ok());
    assert!(verify(Some("10.0.0"), 2).is_ok());
    assert!(verify(None, 2).is_err());
}

#[tokio::test]
async fn integration_listing_and_parallel_probes_share_one_upgrade() {
    let f = Fixture::new();
    let versions = f.versions();
    let (list, guard, check) = tokio::join!(
        biased;
        crate::integrations::list_integrations(&f.state, &f.harness),
        ensure_cli_installed_with(&f.state, &f.harness),
        crate::version::check_versions(&f.state, &versions),
    );
    let list = list.unwrap();
    assert!(list.installed, "{:?}", list.detail);
    assert_eq!(list.integrations[0].id, "test");
    drop(guard.unwrap());
    assert_eq!(check.versions[0].version.as_deref(), Some("2.0.1"));
    assert!(f.state.probe_cache.models_epoch(&f.harness.id).await > 0);
    f.assert_one_install();
}

#[tokio::test]
async fn auth_status_upgrades_before_running_the_status_command() {
    let mut f = Fixture::new();
    let spec = f.harness.auth.as_mut().unwrap();
    spec.integration_api = None;
    spec.status_args = vec!["status".into()];
    let req = AcpProxyAuthStatusReq {
        harness: f.harness.clone(),
    };
    let status = crate::auth::check_status(&f.state, &req).await;
    assert_eq!(status.state, AcpAuthState::SignedIn, "{:?}", status.detail);
    f.assert_one_install();
}

#[tokio::test]
async fn version_check_can_upgrade_with_only_an_update_command() {
    let mut f = Fixture::new();
    f.harness.update.as_mut().unwrap().update_command =
        f.harness.auth.take().unwrap().install_command;
    let checked = crate::version::check_versions(&f.state, &f.versions()).await;
    assert_eq!(checked.versions[0].version.as_deref(), Some("2.0.1"));
    drop(
        ensure_cli_installed_with(&f.state, &f.harness)
            .await
            .unwrap(),
    );
    f.assert_one_install();
}

#[tokio::test]
async fn failed_upgrade_blocks_legacy_use_and_backs_off() {
    let mut f = Fixture::new();
    f.harness.auth.as_mut().unwrap().install_command = Some(format!(
        "echo install >> '{}/count'; echo 'download failed' >&2; exit 1",
        f.dir.display()
    ));
    let list = crate::integrations::list_integrations(&f.state, &f.harness)
        .await
        .unwrap();
    assert!(!list.installed);
    let detail = list.detail.unwrap();
    assert!(
        detail.contains("1.4.2") && detail.contains("v2+") && detail.contains("download failed")
    );
    let req = AcpProxyAuthStatusReq {
        harness: f.harness.clone(),
    };
    let status = crate::auth::check_status(&f.state, &req).await;
    assert_eq!(status.detail.as_ref(), Some(&detail));
    let checked = crate::version::check_versions(&f.state, &f.versions()).await;
    assert_eq!(checked.versions[0].version.as_deref(), Some("1.4.2"));
    assert_eq!(checked.versions[0].detail.as_ref(), Some(&detail));
    let models = crate::models::discover_models(&f.state, &f.harness, false).await;
    assert_eq!(models.unwrap_err(), detail);
    let mut turn = sample_req("fixture", f.harness.protocol, Default::default());
    turn.harness = f.harness.clone();
    let response = crate::run_turn_stream(
        axum::extract::State(f.state.clone()),
        axum::http::HeaderMap::new(),
        axum::Json(crate::operations::Submission {
            operation_id: None,
            request: turn,
        }),
    )
    .await;
    let body = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    assert!(std::str::from_utf8(&body).unwrap().contains(&detail));
    f.assert_one_install();
}

#[tokio::test]
async fn installer_must_actually_replace_the_legacy_binary() {
    let mut f = Fixture::new();
    f.harness.auth.as_mut().unwrap().install_command = Some("true".into());
    let req = AcpProxyInstallReq {
        harness: f.harness.clone(),
    };
    let err = crate::integrations::install_harness(&f.state, &req)
        .await
        .unwrap_err();
    assert!(matches!(err, crate::version::UpdateError::Failed(msg) if msg.contains("1.4.2")));
    assert!(
        ensure_cli_installed_with(&f.state, &f.harness)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn automatic_upgrade_waits_for_active_users_to_release_the_command() {
    let f = Fixture::new();
    let reader = f.state.command_lock(&f.harness.command).read_owned().await;
    let err = ensure_cli_installed_with(&f.state, &f.harness)
        .await
        .unwrap_err();
    assert!(err.contains("busy"));
    assert!(!f.dir.join("count").exists());
    drop(reader);
    drop(
        ensure_cli_installed_with(&f.state, &f.harness)
            .await
            .unwrap(),
    );
    f.assert_one_install();
}

#[tokio::test]
async fn unverifiable_cli_version_does_not_block_or_install() {
    let f = Fixture::new();
    let binary = f.dir.join("fixture-cli");
    fs::write(&binary, "#!/bin/sh\necho 'no version reported'\n").unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
    let guard = ensure_cli_installed_with(&f.state, &f.harness).await;
    assert!(guard.is_ok());
    assert!(!f.dir.join("count").exists());
    let checked = crate::version::check_versions(&f.state, &f.versions()).await;
    assert_eq!(
        checked.versions[0].detail.as_deref(),
        Some("no version reported")
    );
}

#[tokio::test]
async fn passive_checks_leave_missing_and_unconstrained_clis_alone() {
    let mut f = Fixture::new();
    let spec = f.harness.update.take();
    let checked = crate::version::check_versions(&f.state, &f.versions()).await;
    assert_eq!(checked.versions[0].version.as_deref(), Some("1.4.2"));
    f.harness.update = spec;
    fs::remove_file(f.dir.join("fixture-cli")).unwrap();
    let list = crate::integrations::list_integrations(&f.state, &f.harness)
        .await
        .unwrap();
    assert!(!list.installed);
    assert!(!f.dir.join("count").exists());
    drop(
        ensure_cli_installed_with(&f.state, &f.harness)
            .await
            .unwrap(),
    );
    f.assert_one_install();
}
