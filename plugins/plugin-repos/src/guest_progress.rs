use super::HostError;
use nacho_sdk::ephemeral::{Ephemeral, Lease};

const ACTIVITY: Ephemeral = Ephemeral("plugin_repos_activity");

pub(crate) struct Progress {
    pub syncing: Operation,
    pub updating: Operation,
}

impl Default for Progress {
    fn default() -> Self {
        Self {
            syncing: Operation("syncing"),
            updating: Operation("updating"),
        }
    }
}

pub(crate) struct Operation(&'static str);

pub(crate) struct Guard<'a>(Lease, std::marker::PhantomData<&'a Operation>);

impl Operation {
    pub fn ids(&self) -> Vec<String> {
        ACTIVITY.get(self.0).ok().flatten().unwrap_or_default()
    }

    pub fn start(&self, ids: &[String]) -> Result<Guard<'_>, HostError> {
        ACTIVITY
            .claim(self.0, ids)
            .map_err(|error| HostError::new(error.code, error.message))?
            .map(|lease| Guard(lease, std::marker::PhantomData))
            .ok_or_else(|| HostError::new("busy", "Already in progress. Try again shortly."))
    }
}

impl Guard<'_> {
    pub fn remaining(&self, ids: &[String]) {
        let _ = self.0.replace(ids);
    }
}
