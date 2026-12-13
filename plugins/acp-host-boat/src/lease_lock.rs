use std::future::poll_fn;
use std::sync::Mutex;
use std::task::Poll;

use nacho_kernel::KernelError;

use crate::lease::{now_epoch_ms, sleep_ms};

const WAIT_MS: u64 = 15_000;

#[derive(Default)]
struct State {
    generation: u64,
    expires_ms: u64,
}

#[derive(Default)]
pub struct LeaseLock(Mutex<State>);

struct Holder<'a> {
    lock: &'a LeaseLock,
    generation: u64,
}

impl Drop for Holder<'_> {
    fn drop(&mut self) {
        let mut state = self.lock.0.lock().unwrap_or_else(|err| err.into_inner());
        if state.generation == self.generation {
            state.expires_ms = 0;
        }
    }
}

impl LeaseLock {
    fn try_acquire(&self, now: u64, lease_ms: u64) -> Option<Holder<'_>> {
        let mut state = self.0.lock().unwrap_or_else(|err| err.into_inner());
        if state.expires_ms > now {
            return None;
        }
        state.generation = state.generation.wrapping_add(1);
        state.expires_ms = now.saturating_add(lease_ms);
        Some(Holder {
            lock: self,
            generation: state.generation,
        })
    }

    async fn acquire(
        &self,
        lease_ms: u64,
        clock: impl Fn() -> u64,
        sleep: impl AsyncFn(u64),
    ) -> Result<Holder<'_>, KernelError> {
        let deadline = clock().saturating_add(WAIT_MS);
        let mut delay = 25;
        loop {
            let now = clock();
            if now >= deadline {
                return Err(KernelError::plugin(
                    "lease_busy",
                    "Timed out waiting for exclusive access",
                ));
            }
            if let Some(holder) = self.try_acquire(now, lease_ms) {
                return Ok(holder);
            }
            sleep(delay.min(deadline - now)).await;
            delay = (delay * 2).min(250);
        }
    }

    pub async fn run<T>(
        &self,
        lease_ms: u64,
        work: impl Future<Output = Result<T, KernelError>>,
    ) -> Result<T, KernelError> {
        let holder = self.acquire(lease_ms, now_epoch_ms, sleep_ms).await?;
        let mut work = std::pin::pin!(work);
        poll_fn(|cx| {
            let now = now_epoch_ms();
            let mut state = self.0.lock().unwrap_or_else(|err| err.into_inner());
            if state.generation != holder.generation || now >= state.expires_ms {
                return Poll::Ready(Err(KernelError::plugin(
                    "lease_expired",
                    "Exclusive access expired",
                )));
            }
            state.expires_ms = now.saturating_add(lease_ms);
            drop(state);
            work.as_mut().poll(cx)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::block_on;
    use std::cell::Cell;

    #[test]
    fn leaked_holder_bounds_wait_and_is_reclaimed() -> Result<(), KernelError> {
        let lock = LeaseLock::default();
        let now = Cell::new(0);
        let acquire = || {
            lock.acquire(
                WAIT_MS + 100,
                || now.get(),
                async |ms| now.set(now.get() + ms),
            )
        };
        std::mem::forget(block_on(acquire())?);
        assert!(
            matches!(block_on(acquire()), Err(KernelError::Plugin { code, .. }) if code == "lease_busy")
        );
        assert_eq!(now.get(), WAIT_MS);
        let _replacement = block_on(acquire())?;
        assert!(now.get() >= WAIT_MS + 100);
        Ok(())
    }

    #[test]
    fn cancelling_work_releases_immediately() {
        use std::task::{Context, Waker};
        let lock = LeaseLock::default();
        {
            let mut work = std::pin::pin!(
                lock.run(WAIT_MS, std::future::pending::<Result<(), KernelError>>())
            );
            assert!(
                work.as_mut()
                    .poll(&mut Context::from_waker(Waker::noop()))
                    .is_pending()
            );
            assert!(lock.try_acquire(now_epoch_ms(), WAIT_MS).is_none());
        }
        assert!(lock.try_acquire(now_epoch_ms(), WAIT_MS).is_some());
    }

    #[test]
    fn stale_holder_cannot_resume_or_release_a_successor() -> Result<(), KernelError> {
        use std::task::{Context, Waker};
        let lock = LeaseLock::default();
        let mut cx = Context::from_waker(Waker::noop());
        let mut stale =
            std::pin::pin!(lock.run(1000, std::future::pending::<Result<(), KernelError>>()));
        assert!(stale.as_mut().poll(&mut cx).is_pending());
        let later = now_epoch_ms() + 1000;
        let replacement = lock
            .try_acquire(later, 1000)
            .ok_or_else(|| KernelError::plugin("test", "still locked"))?;
        assert!(
            matches!(stale.as_mut().poll(&mut cx), Poll::Ready(Err(KernelError::Plugin { code, .. })) if code == "lease_expired")
        );
        assert!(lock.try_acquire(later, 1000).is_none());
        drop(replacement);
        assert!(lock.try_acquire(later, 1000).is_some());
        Ok(())
    }
}
