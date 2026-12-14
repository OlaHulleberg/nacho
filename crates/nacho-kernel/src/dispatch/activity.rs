use std::sync::{Arc, Mutex, PoisonError, Weak};

use crate::{Caller, KernelError, Payload, scope::DisposeFn};

pub(super) struct Activity {
    owner: String,
    active: Mutex<Weak<Invocation>>,
}

#[derive(Default)]
struct Progress {
    value: Option<Payload>,
    cleanup: Option<DisposeFn>,
}

impl Drop for Progress {
    fn drop(&mut self) {
        if let Some(cleanup) = self.cleanup.take() {
            cleanup();
        }
    }
}

pub(super) struct Invocation {
    parent: Weak<Invocation>,
    activity: Arc<Activity>,
    progress: Mutex<Progress>,
}

tokio::task_local! {
    static CURRENT: Arc<Invocation>;
}

impl Activity {
    pub(super) fn new(owner: String) -> Arc<Self> {
        Arc::new(Self {
            owner,
            active: Mutex::default(),
        })
    }

    pub(super) fn enter(self: &Arc<Self>, caller: &Caller) -> Arc<Invocation> {
        let parent = CURRENT
            .try_with(|current| {
                (caller.plugin_id() == Some(current.activity.owner.as_str()))
                    .then(|| Arc::downgrade(current))
            })
            .ok()
            .flatten()
            .unwrap_or_default();
        Arc::new(Invocation {
            parent,
            activity: self.clone(),
            progress: Mutex::default(),
        })
    }

    fn active(&self) -> std::sync::MutexGuard<'_, Weak<Invocation>> {
        self.active.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Invocation {
    pub(super) fn scope<F: Future>(self: Arc<Self>, future: F) -> impl Future<Output = F::Output> {
        CURRENT.scope(self, future)
    }
}

fn parent() -> Option<Arc<Invocation>> {
    CURRENT
        .try_with(|call| call.parent.upgrade())
        .ok()
        .flatten()
}

pub fn caller_progress() -> Option<Payload> {
    let active = parent()?.activity.active().upgrade()?;
    active
        .progress
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .value
        .clone()
}

pub fn set_caller_progress(
    value: Option<Payload>,
    cleanup: Option<DisposeFn>,
) -> Result<(), KernelError> {
    let invocation = parent().ok_or_else(|| KernelError::plugin("inactive", "No active caller"))?;
    let mut active = invocation.activity.active();
    if active.strong_count() > 0 && !active.ptr_eq(&Arc::downgrade(&invocation)) {
        return Err(KernelError::plugin("busy", "Another call is active"));
    }
    let mut progress = invocation
        .progress
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    progress.value = value;
    progress.cleanup = cleanup;
    *active = if progress.value.is_some() {
        Arc::downgrade(&invocation)
    } else {
        Weak::new()
    };
    Ok(())
}
