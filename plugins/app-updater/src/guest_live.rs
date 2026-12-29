use super::{HostError, Mode, VecDeque, View};
use crate::managed::Entry;
use nacho_contracts::{services, timer::SleepReq};
use nacho_sdk::ephemeral::{Ephemeral, Lease};
use nacho_sdk::{PluginCtx, PluginError};
use std::collections::BTreeSet;
use std::ops::{Deref, DerefMut};

const LIVE: Ephemeral = Ephemeral("app_updater_live");

#[derive(Default)]
pub(crate) struct Live;

fn host_error(error: PluginError) -> HostError {
    HostError::new(error.code, error.message)
}

impl Live {
    pub async fn write(&self) -> Result<Lease, HostError> {
        loop {
            if let Some(lease) = LIVE.claim("writing", true).map_err(host_error)? {
                return Ok(lease);
            }
            PluginCtx
                .call_json::<_, serde_json::Value>(
                    services::TIMER,
                    "sleep",
                    &SleepReq { delay_ms: 10 },
                )
                .map_err(host_error)?;
        }
    }

    pub fn edit_pending(&self, edit: impl Fn(&mut VecDeque<Mode>)) -> Result<(), HostError> {
        LIVE.update("view", |v: &mut View| edit(&mut v.pending))
            .map(|_| ())
            .map_err(host_error)
    }

    pub fn set_launch_revision(&self, revision: Option<String>) {
        if let Some(revision) = revision {
            let _ = LIVE.put("launch_revision", revision);
        } else {
            let _ = LIVE.remove("launch_revision");
        }
    }

    pub fn set_launch(&self, items: Option<Vec<Entry>>) {
        if let Some(items) = items {
            let _ = LIVE.put("launch", items);
        } else {
            let _ = LIVE.remove("launch");
        }
    }

    pub fn take_launch(&self) -> Option<Vec<Entry>> {
        let items = LIVE.get("launch").ok().flatten()?;
        let _ = LIVE.remove("launch");
        Some(items)
    }

    pub fn view(&self) -> Edit {
        let mut view = LIVE.get::<View>("view").ok().flatten().unwrap_or_default();
        if let Ok(Some(revision)) = LIVE.get::<String>("launch_revision") {
            view.launch_revision = Some(revision);
        }
        if !matches!(LIVE.get("running"), Ok(Some(true))) {
            view.progress = None;
            view.desktop_updating = false;
            view.active.clear();
        }
        Edit {
            before: view.clone(),
            view,
        }
    }

    pub fn try_start(&self) -> Result<Option<Lease>, HostError> {
        let Some(run) = LIVE.claim("running", true).map_err(host_error)? else {
            return Ok(None);
        };
        LIVE.update("view", |v: &mut View| {
            v.progress = Some("Checking for updates…".into());
            v.active.clear();
            v.desktop_updating = false;
        })
        .map_err(host_error)?;
        Ok(Some(run))
    }
}

pub(crate) struct Edit {
    before: View,
    view: View,
}

impl Deref for Edit {
    type Target = View;
    fn deref(&self) -> &View {
        &self.view
    }
}

impl DerefMut for Edit {
    fn deref_mut(&mut self) -> &mut View {
        &mut self.view
    }
}

fn merge(set: &mut BTreeSet<String>, before: &BTreeSet<String>, after: &BTreeSet<String>) {
    for key in before.difference(after) {
        set.remove(key);
    }
    set.extend(after.difference(before).cloned());
}

impl Drop for Edit {
    fn drop(&mut self) {
        let old = &self.before;
        let new = &self.view;
        if old == new {
            return;
        }
        let _ = LIVE.update("view", |view: &mut View| {
            if old.launch_revision != new.launch_revision {
                view.launch_revision.clone_from(&new.launch_revision);
            }
            if old.queue_error != new.queue_error {
                view.queue_error.clone_from(&new.queue_error);
            }
            if old.desktop_notice != new.desktop_notice {
                view.desktop_notice.clone_from(&new.desktop_notice);
            }
            if old.desktop_error != new.desktop_error {
                view.desktop_error.clone_from(&new.desktop_error);
            }
            if old.desktop_updating != new.desktop_updating {
                view.desktop_updating = new.desktop_updating;
            }
            if old.retry_scheduled != new.retry_scheduled {
                view.retry_scheduled = new.retry_scheduled;
            }
            if old.progress != new.progress {
                view.progress.clone_from(&new.progress);
            }
            merge(&mut view.active, &old.active, &new.active);
            merge(&mut view.failed, &old.failed, &new.failed);
            merge(&mut view.deferred, &old.deferred, &new.deferred);
        });
    }
}
