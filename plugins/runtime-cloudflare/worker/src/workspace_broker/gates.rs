use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, Weak};

#[derive(Clone, Default)]
pub(crate) struct SessionGates {
    gates: Arc<Mutex<BTreeMap<String, Weak<futures_util::lock::Mutex<()>>>>>,
}

impl SessionGates {
    pub(crate) async fn lock(&self, session_id: &str) -> futures_util::lock::OwnedMutexGuard<()> {
        let mutex = {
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
        };
        mutex.lock_owned().await
    }
}
