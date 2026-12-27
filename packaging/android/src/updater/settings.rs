use super::{APK, Installed, Latest};
use nacho_contracts::app_update::{AppEnvironment, AvailableUpdate, CheckUpdateRes, InstallKind};
use std::time::Duration;

const TARGET: &str = "android-aarch64";

pub(crate) fn use_cache(background: bool, age: Duration) -> bool {
    background && age < Duration::from_secs(900)
}

pub(crate) fn environment(local: &Installed) -> AppEnvironment {
    AppEnvironment {
        current_version: local.version_name.clone(),
        target: Some(TARGET.into()),
        install_kind: InstallKind::AndroidApk,
        self_update_supported: local.automatic(),
        managed_hint: (!local.automatic())
            .then(|| "Debug build — install updates manually.".into()),
    }
}

pub(crate) fn checked(local: &Installed, latest: Option<&Latest>) -> CheckUpdateRes {
    let update = latest
        .filter(|release| local.automatic() && release.available(local) == Ok(true))
        .map(|release| AvailableUpdate {
            current_version: local.version_name.clone(),
            version: release.version_name.clone(),
            pub_date: None,
            notes: None,
            target: TARGET.into(),
            format: "apk".into(),
            download_url: APK.into(),
        });
    CheckUpdateRes {
        env: environment(local),
        update,
    }
}

#[derive(Default)]
pub(crate) enum Status {
    #[default]
    Idle,
    Ready(Latest),
    Permission(Latest),
    Installing(String),
}

impl Status {
    pub(crate) fn show_bar(&self, welcome: bool) -> bool {
        welcome
            && matches!(
                self,
                Self::Ready(_) | Self::Permission(_) | Self::Installing(_)
            )
    }
}
