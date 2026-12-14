const TTL_MS: u64 = 90_000;

pub(crate) fn recent(last_seen: Option<u64>, now: u64) -> bool {
    last_seen.is_some_and(|at| now.saturating_sub(at) < TTL_MS)
}

pub(crate) fn lease_busy(
    last_seen: u64,
    deadlines: impl IntoIterator<Item = u64>,
    now: u64,
) -> bool {
    recent(Some(last_seen), now) && deadlines.into_iter().any(|deadline| deadline > now)
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn heartbeat(
    env: &worker::Env,
    session_id: String,
) -> futures_channel::oneshot::Sender<()> {
    use futures_util::future::select;
    use std::time::Duration;

    let env = env.clone();
    let (stop, stopped) = futures_channel::oneshot::channel();
    wasm_bindgen_futures::spawn_local(async move {
        let pulse = async {
            loop {
                let pool = crate::sandbox_cf::pool_request::<_, bool>(
                    &env,
                    "https://nacho.internal/internal/turn-heartbeat",
                    &(),
                );
                let _ = futures_util::join!(
                    crate::deadline::within(5000, pool),
                    crate::account::heartbeat(&env, &session_id)
                );
                worker::Delay::from(Duration::from_millis(TTL_MS / 3)).await;
            }
        };
        futures_util::pin_mut!(pulse);
        let _ = select(stopped, pulse).await;
    });
    stop
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leases_need_a_live_holder_and_a_recent_heartbeat() {
        assert!(!lease_busy(100, std::iter::empty(), 200));
        assert!(!lease_busy(100, [199, 200], 200));
        assert!(lease_busy(100, [199, 201], 200));
        assert!(!lease_busy(100, [100_000], 90_100));
    }

    #[test]
    fn heartbeat_expires_at_ninety_seconds_and_refreshes_on_activity() {
        assert!(!recent(None, 0));
        assert!(recent(Some(100), 90_099));
        assert!(!recent(Some(100), 90_100));
        assert!(recent(Some(30_100), 90_100));
        assert!(!recent(Some(30_100), 120_100));
    }
}
