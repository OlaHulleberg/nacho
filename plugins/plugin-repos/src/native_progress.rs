use super::HostError;

#[derive(Default)]
pub(crate) struct Progress {
    pub syncing: Operation,
    pub updating: Operation,
}

#[derive(Default)]
pub(crate) struct Operation(std::sync::Mutex<Vec<String>>);

pub(crate) struct Guard<'a>(&'a Operation);

impl Operation {
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<String>> {
        self.0.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub fn ids(&self) -> Vec<String> {
        self.lock().clone()
    }

    pub fn start(&self, ids: &[String]) -> Result<Guard<'_>, HostError> {
        let mut active = self.lock();
        if !active.is_empty() {
            return Err(HostError::new(
                "busy",
                "Already in progress. Try again shortly.",
            ));
        }
        *active = ids.to_vec();
        Ok(Guard(self))
    }
}

impl Guard<'_> {
    pub fn remaining(&self, ids: &[String]) {
        *self.0.lock() = ids.to_vec();
    }
}

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        self.0.lock().clear();
    }
}
