use super::{HostError, View};
use crate::managed::Entry;
use nacho_sdk::ephemeral::{Ephemeral, Lease};
use std::collections::BTreeSet;
use std::ops::{Deref, DerefMut};

const LIVE: Ephemeral = Ephemeral("app_updater_live");

#[derive(Default)]
pub(crate) struct Live;

fn claim(key: &str) -> Result<Lease, HostError> {
    LIVE.claim(key, true)
        .map_err(|error| HostError::new(error.code, error.message))?
        .ok_or_else(|| HostError::new("busy", "Another update is in progress."))
}

impl Live {
    pub async fn write(&self) -> Result<Lease, HostError> {
        claim("writing")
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
        if !matches!(LIVE.get("running"), Ok(Some(true))) {
            view.progress = None;
            view.active.clear();
        }
        Edit {
            before: view.clone(),
            view,
        }
    }

    pub fn start(&self) -> Result<Lease, HostError> {
        let run = claim("running")?;
        LIVE.update("view", |v: &mut View| {
            v.progress = Some("Checking for updates…".into());
            v.active.clear();
        })
        .map_err(|e| HostError::new(e.code, e.message))?;
        Ok(run)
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
