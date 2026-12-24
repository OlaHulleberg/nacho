pub(crate) const TTL_MS: u64 = 90_000;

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
pub(crate) async fn gate_turn(env: &worker::Env, session_id: &str, root_id: &str) {
    let body = serde_json::json!({"session_id": session_id, "root_id": root_id});
    let pool = crate::sandbox_cf::pool_request::<_, bool>(
        env,
        "https://nacho.internal/internal/turn-gate",
        &body,
    );
    let _ = crate::deadline::within(65_000, pool).await;
}

#[cfg(target_arch = "wasm32")]
pub(crate) async fn finish_turn(env: &worker::Env, session_id: &str) {
    let body = serde_json::json!({"session_id": session_id});
    let pool = crate::sandbox_cf::pool_request::<_, bool>(
        env,
        "https://nacho.internal/internal/turn-end",
        &body,
    );
    let _ = crate::deadline::within(5_000, pool).await;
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
            let body = serde_json::json!({"session_id": &session_id});
            loop {
                let pool = crate::sandbox_cf::pool_request::<_, bool>(
                    &env,
                    "https://nacho.internal/internal/turn-heartbeat",
                    &body,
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
