use crate::host::HostError;
use nacho_contracts::managed_updates::UpdateStatus;
use std::collections::BTreeSet;
use std::sync::{Mutex, MutexGuard};

#[derive(Default)]
pub(crate) struct Live {
    pub launch_inventory: Mutex<Option<Vec<crate::managed::Entry>>>,
    pub writes: tokio::sync::Mutex<()>,
    view: Mutex<View>,
}

#[derive(Clone, Default)]
pub(crate) struct View {
    pub launch_revision: Option<String>,
    pub progress: Option<String>,
    pub active: BTreeSet<String>,
    pub deferred: BTreeSet<String>,
    pub failed: BTreeSet<String>,
    pub desktop_error: Option<String>,
    pub retry_scheduled: bool,
}

impl View {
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

pub(crate) struct Run<'a>(&'a Live);
impl Live {
    pub fn view(&self) -> MutexGuard<'_, View> {
        self.view.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn start(&self) -> Result<Run<'_>, HostError> {
        let mut v = self.view();
        if v.progress.is_some() {
            return Err(HostError::new("busy", "Another update is in progress."));
        }
        v.progress = Some("Checking for updates…".into());
        Ok(Run(self))
    }
}
impl Drop for Run<'_> {
    fn drop(&mut self) {
        let mut v = self.0.view();
        v.active.clear();
        v.progress = None;
    }
}
