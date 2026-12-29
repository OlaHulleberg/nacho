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

