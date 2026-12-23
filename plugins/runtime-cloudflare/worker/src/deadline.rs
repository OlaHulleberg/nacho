pub(crate) const DEFAULT_MS: u64 = 60_000;
pub(crate) fn request_ms(timeout: Option<u64>) -> u64 {
    timeout.filter(|ms| *ms > 0).unwrap_or(DEFAULT_MS)
}

pub(crate) fn exec_ms(requested: u64) -> u64 {
    request_ms(Some(requested)).saturating_add(60_000)
}

#[cfg(target_arch = "wasm32")]
pub(crate) async fn within<T>(ms: u64, work: impl Future<Output = T>) -> Option<T> {
    use futures_util::future::{Either, select};
    use std::time::Duration;

    let delay = worker::Delay::from(Duration::from_millis(ms));
    futures_util::pin_mut!(work, delay);
    match select(work, delay).await {
        Either::Left((output, _)) => Some(output),
        Either::Right(_) => None,
    }
}
