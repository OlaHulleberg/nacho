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
pub fn timer(id: &str, delay_ms: u64) -> nacho_contracts::timer::ScheduleTimerReq {
    nacho_contracts::timer::ScheduleTimerReq {
        timer_id: Some(format!("update:{id}")),
        delay_ms,
        owner_plugin_id: "nacho.runtime".into(),
        topic: "runtime.update.watchdog".into(),
        payload: serde_json::json!({"session_id":id}),
    }
}
#[cfg(target_arch = "wasm32")]
pub async fn try_gate_turn(
    env: &worker::Env,
    body: &serde_json::Value,
) -> Option<serde_json::Value> {
    crate::deadline::within(
        5000,
        crate::sandbox_cf::pool_request(env, "https://nacho.internal/internal/turn-gate", body),
    )
    .await?
    .ok()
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
    session: Option<nacho_contracts::session::SessionMeta>,
    body: serde_json::Value,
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
                    &body,
                );
                let _ = futures_util::join!(
                    crate::deadline::within(5000, pool),
                    crate::account::heartbeat(&env, session.as_ref())
                );
                worker::Delay::from(Duration::from_millis(TTL_MS / 3)).await;
            }
        };
        futures_util::pin_mut!(pulse);
        let _ = select(stopped, pulse).await;
    });
    stop
}
