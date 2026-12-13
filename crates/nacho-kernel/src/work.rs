use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(not(target_arch = "wasm32"))]
use tokio::sync::{OwnedRwLockReadGuard, RwLock, RwLockWriteGuard};

#[derive(Default)]
pub(crate) struct WorkGate {
    count: Arc<AtomicUsize>,
    #[cfg(not(target_arch = "wasm32"))]
    gate: Arc<RwLock<()>>,
}

impl WorkGate {
    pub(crate) fn count(&self) -> usize {
        self.count.load(Ordering::Acquire)
    }

    pub(crate) async fn enter(&self) -> ActiveWork {
        #[cfg(not(target_arch = "wasm32"))]
        let permit = self.gate.clone().read_owned().await;
        self.count.fetch_add(1, Ordering::AcqRel);
        ActiveWork {
            count: self.count.clone(),
            #[cfg(not(target_arch = "wasm32"))]
            _permit: permit,
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn try_exclusive(&self) -> Option<RwLockWriteGuard<'_, ()>> {
        self.gate.try_write().ok()
    }
}

pub(crate) struct ActiveWork {
    count: Arc<AtomicUsize>,
    #[cfg(not(target_arch = "wasm32"))]
    _permit: OwnedRwLockReadGuard<()>,
}

impl Drop for ActiveWork {
    fn drop(&mut self) {
        self.count.fetch_sub(1, Ordering::AcqRel);
    }
}

#[cfg(test)]
mod tests;
