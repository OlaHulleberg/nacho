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

#[cfg(test)]
mod tests {
    use super::*;
    use std::task::{Context, Waker};

    #[test]
    fn cancellation_wakes_a_stalled_stream_but_not_siblings_or_replacements() {
        let streams = Streams::default();
        let start = |id| streams.run::<()>(id, std::future::pending());
        let mut first = std::pin::pin!(start("thread"));
        let mut sibling = std::pin::pin!(start("child"));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(first.as_mut().poll(&mut cx).is_pending());
        assert!(sibling.as_mut().poll(&mut cx).is_pending());
        streams.cancel("thread");
        assert!(matches!(
            first.as_mut().poll(&mut cx),
            std::task::Poll::Ready(Err(_))
        ));
        assert!(sibling.as_mut().poll(&mut cx).is_pending());
        let mut replacement = std::pin::pin!(start("thread"));
        assert!(replacement.as_mut().poll(&mut cx).is_pending());
    }
}
