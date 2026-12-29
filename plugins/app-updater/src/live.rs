use crate::coordinator::Mode;
use crate::host::HostError;
use nacho_contracts::managed_updates::UpdateStatus;
use std::collections::{BTreeSet, VecDeque};
#[cfg(not(target_os = "wasi"))]
use std::sync::{Mutex, MutexGuard};

#[cfg(not(target_os = "wasi"))]
#[derive(Default)]
pub(crate) struct Live {
    pub launch_inventory: Mutex<Option<Vec<crate::managed::Entry>>>,
    pub writes: tokio::sync::Mutex<()>,
    view: Mutex<View>,
}

#[derive(Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct View {
    pub launch_revision: Option<String>,
    pub progress: Option<String>,
    pub active: BTreeSet<String>,
    #[serde(default)]
    pub pending: VecDeque<Mode>,
    #[serde(default)]
    pub queue_error: Option<String>,
    pub deferred: BTreeSet<String>,
    pub failed: BTreeSet<String>,
    #[serde(default)]
    pub desktop_notice: Option<String>,
    pub desktop_error: Option<String>,
    #[serde(default)]
    pub desktop_updating: bool,
    pub retry_scheduled: bool,
}

impl View {
    pub fn reset_app_feedback(&mut self) {
        self.desktop_notice = None;
        self.desktop_error = None;
    }

    pub fn queued(&self, key: &str) -> bool {
        self.pending.iter().any(|mode| match mode {
            Mode::Plugin(id) => key.strip_prefix("plugin:") == Some(id.as_str()),
            Mode::ApplyComponent(item) | Mode::RetryRuntime(item) => item == key,
            _ => false,
        })
    }

    pub fn desktop_queued(&self, version: &str) -> bool {
        self.pending
            .iter()
            .any(|mode| matches!(mode, Mode::Install(v) if version == v))
    }

    pub fn status(&self, key: &str, base: UpdateStatus) -> UpdateStatus {
        if self.active.contains(key) {
            UpdateStatus::Updating
        } else if self.failed.contains(key) {
            UpdateStatus::Failed
        } else {
            base
        }
    }
    pub fn clear(&mut self, key: &str) {
        self.deferred.remove(key);
        self.failed.remove(key);
    }
}

#[cfg(not(target_os = "wasi"))]
pub(crate) struct Run<'a>(&'a Live);
#[cfg(not(target_os = "wasi"))]
impl Live {
    pub async fn write(&self) -> Result<tokio::sync::MutexGuard<'_, ()>, HostError> {
        Ok(self.writes.lock().await)
    }
    pub fn set_launch_revision(&self, revision: Option<String>) {
        self.view().launch_revision = revision;
    }
    pub fn set_launch(&self, items: Option<Vec<crate::managed::Entry>>) {
        *self
            .launch_inventory
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = items;
    }
    pub fn take_launch(&self) -> Option<Vec<crate::managed::Entry>> {
        self.launch_inventory
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    pub fn view(&self) -> MutexGuard<'_, View> {
        self.view.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn edit_pending(&self, edit: impl Fn(&mut VecDeque<Mode>)) -> Result<(), HostError> {
        edit(&mut self.view().pending);
        Ok(())
    }

    pub fn try_start(&self) -> Result<Option<Run<'_>>, HostError> {
        let mut v = self.view();
        if v.progress.is_some() {
            return Ok(None);
        }
        v.progress = Some("Checking for updates…".into());
        Ok(Some(Run(self)))
    }
}
#[cfg(not(target_os = "wasi"))]
impl Drop for Run<'_> {
    fn drop(&mut self) {
        let mut v = self.0.view();
        v.active.clear();
        v.progress = None;
        v.desktop_updating = false;
    }
}

#[cfg(target_os = "wasi")]
#[path = "guest_live.rs"]
mod shared;
#[cfg(target_os = "wasi")]
pub(crate) use shared::Live;
