use std::sync::{Arc, Mutex, Weak};

use futures_util::future::{AbortHandle, abortable};
use nacho_kernel::KernelError;

#[derive(Default)]
pub(crate) struct Streams(Mutex<Vec<(String, Weak<AbortHandle>)>>);

impl Streams {
    pub(crate) async fn run<T>(
        &self,
        session: &str,
        work: impl Future<Output = Result<T, KernelError>>,
    ) -> Result<T, KernelError> {
        let (work, handle) = abortable(work);
        let handle = Arc::new(handle);
        {
            let mut active = self.0.lock().unwrap_or_else(|err| err.into_inner());
            active.retain(|(_, handle)| handle.strong_count() > 0);
            active.push((session.to_owned(), Arc::downgrade(&handle)));
        }
        work.await
            .map_err(|_| KernelError::plugin("cancelled", "Stream cancelled"))?
    }

    pub(crate) fn cancel(&self, session: &str) {
        let mut active = self.0.lock().unwrap_or_else(|err| err.into_inner());
        active.retain(|(id, handle)| {
            let Some(handle) = handle.upgrade() else {
                return false;
            };
            if id == session {
                handle.abort();
                return false;
            }
            true
        });
    }
}
