use std::collections::HashMap;
use std::time::Duration;

use nacho_contracts::acp_remote::AcpHarnessProfile;
use tokio::sync::{Mutex, OwnedRwLockReadGuard, OwnedRwLockWriteGuard};
use tokio::time::Instant;

use crate::auth::binary_exists_with;
use crate::state::ProxyState;
use crate::version::{extract_semver, probe_harness_version, run_locked};

const RETRY_DELAY: Duration = Duration::from_secs(60);

#[derive(Default)]
pub(crate) struct UpgradeFailures(Mutex<HashMap<(String, String), (Instant, String)>>);

impl UpgradeFailures {
    async fn recent(&self, harness: &AcpHarnessProfile) -> Option<String> {
        let mut failures = self.0.lock().await;
        failures.retain(|_, (time, _)| time.elapsed() < RETRY_DELAY);
        failures
            .get(&(harness.id.clone(), harness.command.clone()))
            .map(|(_, detail)| detail.clone())
    }

    async fn record(&self, harness: &AcpHarnessProfile, detail: String) {
        self.0.lock().await.insert(
            (harness.id.clone(), harness.command.clone()),
            (Instant::now(), detail),
        );
    }
}

pub(crate) fn minimum(harness: &AcpHarnessProfile) -> Option<u32> {
    harness.update.as_ref()?.min_major_version
}

pub(crate) fn verify(version: Option<&str>, minimum: u32) -> Result<(), String> {
    let Some((version, major)) = version.and_then(extract_semver).and_then(|version| {
        let major = version.split('.').next()?.parse::<u64>().ok()?;
        Some((version, major))
    }) else {
        return Err(format!(
            "Could not verify CLI version (requires v{minimum}+)"
        ));
    };
    if major < u64::from(minimum) {
        return Err(format!(
            "Upgrade required (found {version}, requires v{minimum}+)"
        ));
    }
    Ok(())
}

pub(crate) async fn ready_command(
    state: &ProxyState,
    harness: &AcpHarnessProfile,
) -> Result<OwnedRwLockReadGuard<()>, String> {
    CommandAccess::acquire(state, harness, false)
        .await
        .prepare(state, harness, false)
        .await
}

pub(crate) async fn ensure_cli_installed_with(
    state: &ProxyState,
    harness: &AcpHarnessProfile,
) -> Result<OwnedRwLockReadGuard<()>, String> {
    CommandAccess::acquire(state, harness, true)
        .await
        .prepare(state, harness, true)
        .await
}

pub(crate) enum CommandAccess {
    Shared(OwnedRwLockReadGuard<()>),
    Exclusive(OwnedRwLockWriteGuard<()>),
}

impl CommandAccess {
    pub(crate) async fn acquire(
        state: &ProxyState,
        harness: &AcpHarnessProfile,
        install_missing: bool,
    ) -> Self {
        let lock = state.command_lock(&harness.command);
        let may_install = minimum(harness).is_some() || install_missing;
        if may_install && let Ok(writer) = lock.clone().try_write_owned() {
            return Self::Exclusive(writer);
        }
        Self::Shared(lock.read_owned().await)
    }

    pub(crate) async fn prepare(
        self,
        state: &ProxyState,
        harness: &AcpHarnessProfile,
        install_missing: bool,
    ) -> Result<OwnedRwLockReadGuard<()>, String> {
        if let Some(reason) = install_reason(state, harness, install_missing).await? {
            if let Some(detail) = state.upgrade_failures.recent(harness).await {
                return Err(detail);
            }
            let Self::Exclusive(writer) = self else {
                return Err(format!("{reason}: harness is busy"));
            };
            return install(state, harness, writer, reason).await;
        }
        Ok(match self {
            Self::Shared(reader) => reader,
            Self::Exclusive(writer) => OwnedRwLockWriteGuard::downgrade(writer),
        })
    }
}

async fn install_reason(
    state: &ProxyState,
    harness: &AcpHarnessProfile,
    install_missing: bool,
) -> Result<Option<String>, String> {
    let Some(min) = minimum(harness) else {
        let missing = install_missing
            && !binary_exists_with(&harness.command, &harness.launch.extra_path_dirs);
        return Ok(missing.then(|| "Not installed".to_owned()));
    };
    let probe = probe_harness_version(state, harness).await;
    if !probe.installed {
        return Ok(install_missing.then(|| "Not installed".to_owned()));
    }
    let Some(version) = probe.version.as_deref() else {
        let detail = probe.detail.as_deref().unwrap_or("No version reported");
        return Err(format!(
            "Could not verify CLI version (requires v{min}+): {detail}"
        ));
    };
    Ok(verify(Some(version), min).err())
}

async fn install(
    state: &ProxyState,
    harness: &AcpHarnessProfile,
    writer: OwnedRwLockWriteGuard<()>,
    reason: String,
) -> Result<OwnedRwLockReadGuard<()>, String> {
    let state = state.clone();
    let harness = harness.clone();
    tokio::spawn(async move {
        let command = harness
            .auth
            .as_ref()
            .and_then(|spec| spec.install_command.as_deref())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| harness.update.as_ref()?.update_command.as_deref())
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| format!("{reason}: no installer configured"))?;
        match run_locked(&state, &harness, command).await {
            Ok(res) if res.installed => Ok(OwnedRwLockWriteGuard::downgrade(writer)),
            result => {
                let error = result
                    .err()
                    .unwrap_or_else(|| "CLI not found after installation".to_owned());
                let detail = format!("{reason}: {error}");
                state
                    .upgrade_failures
                    .record(&harness, detail.clone())
                    .await;
                Err(detail)
            }
        }
    })
    .await
    .map_err(|err| format!("Installer task failed: {err}"))?
}
