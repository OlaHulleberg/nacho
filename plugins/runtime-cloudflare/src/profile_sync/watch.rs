use super::*;
use nacho_contracts::http::{HttpWatchReq, HttpWatchRes, HttpWatchTransport};

mod turn;
pub(crate) use turn::{adopt_orphaned, busy};
pub(super) use turn::{apply_active, reconcile};

const ACCOUNT: &str = "account";
const TURN: &str = "turn";

#[derive(Default, Serialize, Deserialize)]
struct Watch {
    session: Option<String>,
    generation: Option<u64>,
    connected: bool,
    attempts: u32,
}

impl Watch {
    async fn read(host: &impl Host, key: &str) -> Result<Self, HostError> {
        Ok(store::get(host, NAMESPACE, &format!("watch:{key}"))
            .await?
            .unwrap_or_default())
    }

    async fn save(&self, host: &impl Host, key: &str) -> Result<(), HostError> {
        store::put_ephemeral(host, NAMESPACE, &format!("watch:{key}"), self).await
    }

    async fn stop(&self, host: &impl Host, key: &str) {
        store::delete(host, NAMESPACE, &format!("watch:{key}")).await;
        if let Some(generation) = self.generation {
            let _ = host
                .call(
                    services::HTTP,
                    "unwatch",
                    json!({"key":key,"generation":generation}),
                )
                .await;
        }
    }

    async fn start(mut self, host: &impl Host, req: HttpWatchReq) -> Result<(), HostError> {
        let result = call_json::<_, _, HttpWatchRes>(host, services::HTTP, "watch", &req).await;
        match result {
            Ok(response) if response.active_writer => self.stop(host, &req.key).await,
            Ok(response) => {
                self.generation = Some(response.generation);
                if let Err(error) = self.save(host, &req.key).await {
                    self.stop(host, &req.key).await;
                    return Err(error);
                }
            }
            Err(error) if matches!(error.code.as_str(), "unknown_method" | "unknown") => {
                self.stop(host, &req.key).await
            }
            Err(_) => self.backoff(host, &req.key).await?,
        }
        Ok(())
    }

    async fn backoff(mut self, host: &impl Host, key: &str) -> Result<(), HostError> {
        self.connected = false;
        self.generation = None;
        let base = (500u64 << self.attempts.min(6)).min(20_000);
        self.attempts = self.attempts.saturating_add(1);
        self.save(host, key).await?;
        let topic = if key == ACCOUNT {
            timers::ACCOUNT_RETRY
        } else {
            timers::TURN_RETRY
        };
        let jitter = u64::from(getrandom::u32().unwrap_or_default()) % (base / 2 + 1);
        timers::schedule(host, topic, base + jitter).await;
        Ok(())
    }
}

pub(super) async fn connected(host: &impl Host) -> bool {
    Watch::read(host, ACCOUNT).await.is_ok_and(|w| w.connected)
}

pub(super) async fn stop(host: &impl Host) {
    for key in [ACCOUNT, TURN] {
        if let Ok(watch) = Watch::read(host, key).await {
            if let Some(id) = &watch.session {
                let _ = turn::remember(host, id).await;
            }
            watch.stop(host, key).await;
        }
    }
}

pub(crate) async fn connect(host: &impl Host, c: &CloudflareConfig) {
    stop(host).await;
    if timers::enabled(c) {
        timers::schedule_pull(host, c).await;
        let _ = account(host, c, Watch::default()).await;
        let _ = reconcile(host, c).await;
    }
}

async fn account(host: &impl Host, c: &CloudflareConfig, watch: Watch) -> Result<(), HostError> {
    if c.device_id.is_none() {
        return Ok(());
    }
    let rev = baseline(host, c).await?.last_pull_rev;
    let url = c
        .worker_url
        .trim_end_matches('/')
        .strip_prefix("http")
        .ok_or_else(invalid)?;
    watch
        .start(
            host,
            HttpWatchReq {
                key: ACCOUNT.into(),
                transport: HttpWatchTransport::Websocket,
                url: format!("ws{url}/sync/watch?after_rev={rev}"),
                headers: api::auth_headers(c),
                session_id: None,
                protocol: None,
            },
        )
        .await
}

pub(super) async fn retry(
    host: &impl Host,
    c: &CloudflareConfig,
    topic: &str,
) -> Result<(), HostError> {
    let key = if topic == timers::ACCOUNT_RETRY {
        ACCOUNT
    } else {
        TURN
    };
    let watch = Watch::read(host, key).await?;
    if watch.generation.is_some() || watch.attempts == 0 {
        return Ok(());
    }
    if key == ACCOUNT {
        account(host, c, watch).await
    } else {
        turn::attach(host, c, watch, true).await
    }
}

pub(super) async fn event(
    host: &impl Host,
    c: &CloudflareConfig,
    data: &Value,
) -> Result<(), HostError> {
    let Some(key @ (ACCOUNT | TURN)) = data["key"].as_str() else {
        return Ok(());
    };
    let mut watch = Watch::read(host, key).await?;
    if watch.generation.is_none() || watch.generation != data["generation"].as_u64() {
        return Ok(());
    }
    match data["kind"].as_str() {
        Some("open") if key == ACCOUNT || watch.attempts > 0 => {
            open_watch(host, c, key, &mut watch).await?;
        }
        Some("message") if key == ACCOUNT => message(host, c, &parse(&data["data"])?).await?,
        Some("closed") if key == TURN => turn::closed(host, c, watch, data).await?,
        Some("closed") => {
            store::delete(host, NAMESPACE, "watch:account").await;
            if data["status"] == 401 {
                api::report_http_status(host, c, 401).await;
                return Ok(());
            }
            timers::schedule_pull(host, c).await;
            if data["code"] != 4001
                && !matches!(data["status"].as_u64(), Some(401 | 403 | 404 | 426))
            {
                watch.backoff(host, key).await?;
            }
        }
        _ => {}
    }
    Ok(())
}

async fn open_watch(
    host: &impl Host,
    c: &CloudflareConfig,
    key: &str,
    watch: &mut Watch,
) -> Result<(), HostError> {
    let reconnected = watch.attempts > 0;
    watch.connected = true;
    watch.attempts = 0;
    watch.save(host, key).await?;
    if key == ACCOUNT {
        crate::followups_cache::selected(host, true).await;
        let _ = replay::probe_selected(host, c, true).await;
        timers::schedule_pull(host, c).await;
        crate::decisions::on_account_open(host, c).await;
        if reconnected {
            refresh_pool_state(host, c).await?;
        }
    }
    Ok(())
}

async fn refresh_pool_state(
    host: &impl Host,
    c: &CloudflareConfig,
) -> Result<(), HostError> {
    crate::pool::updates::mark_all_stale(host).await;
    if crate::rollout::cloud_updates(c) {
        let _ = crate::rollout::fetch_deploy_lease(host, c).await;
    }
    crate::account::emit_pool_updated(host).await?;
    let _ = host
        .emit(
            nacho_contracts::topics::UPDATES_CHANGED,
            json!({"pool_changed": true}),
        )
        .await;
    crate::api::emit_sidebar_slots_updated(host).await;
    Ok(())
}

async fn message(host: &impl Host, c: &CloudflareConfig, frame: &Value) -> Result<(), HostError> {
    if frame["type"] == "decisions_changed" {
        return crate::decisions::handle_changed(host, c, frame).await;
    }
    if frame["type"] == "pool_changed" {
        return refresh_pool_state(host, c).await;
    }
    let changed = match frame["type"].as_str() {
        Some("hello") => apply_active(host, &frame["active_sessions"]).await?,
        Some("changed") => match (frame["session_id"].as_str(), frame["running"].as_bool()) {
            (Some(id), Some(running)) => turn::hint(host, id, running).await?,
            _ => false,
        },
        _ => return Ok(()),
    };
    if frame["rev"].as_u64().unwrap_or_default() > baseline(host, c).await?.last_pull_rev {
        timers::schedule(host, timers::PULL, 100).await;
    }
    reconcile(host, c).await?;
    if changed {
        emit_pull(host).await?;
    }
    Ok(())
}
