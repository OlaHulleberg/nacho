use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, Weak};

#[derive(Clone, Default)]
pub(crate) struct SessionGates {
    gates: Arc<Mutex<BTreeMap<String, Weak<futures_util::lock::Mutex<()>>>>>,
}

impl SessionGates {
    pub(crate) async fn lock(&self, session_id: &str) -> futures_util::lock::OwnedMutexGuard<()> {
        self.mutex(session_id).lock_owned().await
    }
    fn mutex(&self, session_id: &str) -> Arc<futures_util::lock::Mutex<()>> {
        let mut map = self
            .gates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.retain(|_, weak| weak.strong_count() > 0);
        if let Some(existing) = map.get(session_id).and_then(Weak::upgrade) {
            existing
        } else {
            let created = Arc::new(futures_util::lock::Mutex::new(()));
            map.insert(session_id.to_owned(), Arc::downgrade(&created));
            created
        }
    }
    pub(crate) fn try_lock(&self, id: &str) -> Option<futures_util::lock::OwnedMutexGuard<()>> {
        self.mutex(id).try_lock_owned()
    }

    pub(crate) async fn execution(&self, id: &str) -> futures_util::lock::OwnedMutexGuard<()> {
        self.lock(&format!("\0exec:{id}")).await
    }
    pub(crate) fn idle(&self, id: &str) -> Option<futures_util::lock::OwnedMutexGuard<()>> {
        self.mutex(&format!("\0exec:{id}")).try_lock_owned()
    }
}
