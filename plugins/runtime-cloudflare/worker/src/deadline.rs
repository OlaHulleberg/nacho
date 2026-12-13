pub(crate) const DEFAULT_MS: u64 = 60_000;
pub(crate) const MAX_MS: u64 = 3_600_000;

pub(crate) fn request_ms(timeout: Option<u64>) -> u64 {
    timeout
        .filter(|ms| *ms > 0)
        .unwrap_or(DEFAULT_MS)
        .min(MAX_MS)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finite_default_preserves_deploys_and_long_execs() {
        assert_eq!(exec_ms(600_000), 660_000);
        assert_eq!(request_ms(None), 60_000);
        assert_eq!(request_ms(Some(0)), 60_000);
        for ms in [1_500, 30_000, 300_000, 665_000] {
            assert_eq!(request_ms(Some(ms)), ms);
        }
        assert_eq!(request_ms(Some(u64::MAX)), MAX_MS);
    }
}
