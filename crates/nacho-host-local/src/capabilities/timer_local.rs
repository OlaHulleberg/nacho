use super::kernel_control::PluginStage;
use nacho_kernel::dispatch::staging_context;
use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nacho_contracts::timer::{
    CancelOwnerTimersReq, CancelOwnerTimersRes, CancelTimerReq, CancelTimerRes, ScheduleTimerReq,
    ScheduleTimerRes, SleepReq,
};
use nacho_contracts::{services, topics};
use nacho_kernel::{BoxFuture, Context, Kernel, KernelError, Manifest, Payload, PluginInstance};
use serde::Deserialize;
use tokio::task::JoinHandle;

const PLUGIN_ID: &str = "nacho.host.timer-local";
const VERSION: &str = "0.1.0";
const MIN_DELAY_MS: u64 = 50;
const MAX_DELAY_MS: u64 = 86_400_000;
const MAX_SLEEP_MS: u64 = 30_000;
const MAX_TIMERS_PER_OWNER: usize = 64;

struct ActiveTimer {
    owner_plugin_id: String,
    generation: u64,
    handle: JoinHandle<()>,
}

struct TimerSpec {
    timer_id: String,
    owner: String,
    generation: u64,
    delay_ms: u64,
    topic: String,
    payload: serde_json::Value,
}

#[derive(Default)]
pub(crate) struct TimerStage(Mutex<HashMap<String, TimerSpec>>);

impl TimerStage {
    fn pending(&self) -> std::sync::MutexGuard<'_, HashMap<String, TimerSpec>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn insert(&self, spec: TimerSpec) -> Result<(), KernelError> {
        let mut pending = self.pending();
        let count = pending
            .values()
            .filter(|s| s.owner == spec.owner && s.timer_id != spec.timer_id)
            .count();
        if count >= MAX_TIMERS_PER_OWNER {
            return Err(KernelError::plugin(
                "timer_limit",
                "too many pending timers",
            ));
        }
        pending.insert(spec.timer_id.clone(), spec);
        Ok(())
    }

    fn cancel_owner(&self, owner: &str) -> u32 {
        let mut pending = self.pending();
        let previous = pending.len();
        pending.retain(|_, spec| spec.owner != owner);
        u32::try_from(previous - pending.len()).unwrap_or(u32::MAX)
    }

    pub(crate) fn publish(&self, timer: &LocalTimerPlugin, owners: &BTreeSet<String>) {
        let mut active = timer.timers.lock().unwrap_or_else(|e| e.into_inner());
        active.retain(|_, entry| {
            if owners.contains(&entry.owner_plugin_id) {
                entry.handle.abort();
                return false;
            }
            true
        });
        for (_, spec) in self.pending().drain() {
            timer.arm(&mut active, spec);
        }
    }
}

#[derive(Deserialize)]
struct DeactivatedEvent {
    plugin_id: String,
}

pub struct LocalTimerPlugin {
    kernel: Kernel,
    timers: Arc<Mutex<HashMap<String, ActiveTimer>>>,
    seq: AtomicU64,
}

impl LocalTimerPlugin {
    pub fn new(kernel: Kernel) -> Self {
        Self {
            kernel,
            timers: Arc::new(Mutex::new(HashMap::new())),
            seq: AtomicU64::new(1),
        }
    }

    fn schedule(&self, input: Payload) -> Result<Payload, KernelError> {
        let req: ScheduleTimerReq = input.parse_json()?;
        let topic = req.topic.trim().to_owned();
        let owner = req.owner_plugin_id.trim().to_owned();
        if topic.is_empty() || owner.is_empty() {
            return Err(KernelError::plugin(
                "invalid_timer",
                "topic and owner_plugin_id are required",
            ));
        }
        let delay_ms = req.delay_ms.clamp(MIN_DELAY_MS, MAX_DELAY_MS);
        let generation = self.seq.fetch_add(1, Ordering::Relaxed);
        let timer_id = req
            .timer_id
            .map(|id| id.trim().to_owned())
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| format!("timer-{generation}"));
        let spec = TimerSpec {
            timer_id: timer_id.clone(),
            owner,
            generation,
            delay_ms,
            topic,
            payload: req.payload,
        };
        if let Some(stage) = staging_context::<PluginStage>() {
            stage.timers.insert(spec)?;
        } else {
            self.insert_timer(spec)?;
        }
        Payload::json(&ScheduleTimerRes { timer_id, delay_ms })
    }

    fn insert_timer(&self, spec: TimerSpec) -> Result<(), KernelError> {
        let mut guard = self.timers.lock().unwrap_or_else(|e| e.into_inner());
        let replacing = guard
            .get(&spec.timer_id)
            .is_some_and(|entry| entry.owner_plugin_id == spec.owner);
        let owner_count = guard
            .values()
            .filter(|entry| entry.owner_plugin_id == spec.owner)
            .count();
        if !replacing && owner_count >= MAX_TIMERS_PER_OWNER {
            return Err(KernelError::plugin(
                "timer_limit",
                format!(
                    "owner {} exceeded max active timers ({MAX_TIMERS_PER_OWNER})",
                    spec.owner
                ),
            ));
        }
        self.arm(&mut guard, spec);
        Ok(())
    }

    fn arm(&self, guard: &mut HashMap<String, ActiveTimer>, spec: TimerSpec) {
        if let Some(prev) = guard.remove(&spec.timer_id) {
            prev.handle.abort();
        }
        let timer_id = spec.timer_id.clone();
        let owner = spec.owner.clone();
        let generation = spec.generation;
        let handle = spawn_fire_task(self.kernel.clone(), Arc::clone(&self.timers), spec);
        guard.insert(
            timer_id,
            ActiveTimer {
                owner_plugin_id: owner,
                generation,
                handle,
            },
        );
    }

    fn cancel(&self, input: Payload) -> Result<Payload, KernelError> {
        let req: CancelTimerReq = input.parse_json()?;
        if let Some(stage) = staging_context::<PluginStage>() {
            let cancelled = stage.timers.pending().remove(req.timer_id.trim()).is_some();
            return Payload::json(&CancelTimerRes { cancelled });
        }
        let mut guard = self.timers.lock().unwrap_or_else(|e| e.into_inner());
        let cancelled = if let Some(entry) = guard.remove(req.timer_id.trim()) {
            entry.handle.abort();
            true
        } else {
            false
        };
        Payload::json(&CancelTimerRes { cancelled })
    }

    fn cancel_owner_id(&self, owner_plugin_id: &str) -> u32 {
        let mut guard = self.timers.lock().unwrap_or_else(|e| e.into_inner());
        let doomed: Vec<String> = guard
            .iter()
            .filter(|(_, entry)| entry.owner_plugin_id == owner_plugin_id)
            .map(|(id, _)| id.clone())
            .collect();
        let count = u32::try_from(doomed.len()).unwrap_or(u32::MAX);
        for id in doomed {
            if let Some(entry) = guard.remove(&id) {
                entry.handle.abort();
            }
        }
        count
    }

    fn cancel_owner(&self, input: Payload) -> Result<Payload, KernelError> {
        let req: CancelOwnerTimersReq = input.parse_json()?;
        let owner = req.owner_plugin_id.trim();
        let cancelled = match staging_context::<PluginStage>() {
            Some(stage) => stage.timers.cancel_owner(owner),
            None => self.cancel_owner_id(owner),
        };
        Payload::json(&CancelOwnerTimersRes { cancelled })
    }

    fn cancel_all(&self) {
        let mut guard = self.timers.lock().unwrap_or_else(|e| e.into_inner());
        for (_, entry) in guard.drain() {
            entry.handle.abort();
        }
    }
}

async fn sleep(input: Payload) -> Result<Payload, KernelError> {
    let req: SleepReq = input.parse_json()?;
    let delay_ms = req.delay_ms.clamp(1, MAX_SLEEP_MS);
    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
    Payload::json(&serde_json::json!({ "slept_ms": delay_ms }))
}

fn spawn_fire_task(
    kernel: Kernel,
    timers: Arc<Mutex<HashMap<String, ActiveTimer>>>,
    spec: TimerSpec,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(spec.delay_ms)).await;
        let still_current = {
            let mut guard = timers.lock().unwrap_or_else(|e| e.into_inner());
            let matches = guard
                .get(&spec.timer_id)
                .is_some_and(|entry| entry.generation == spec.generation);
            if matches {
                guard.remove(&spec.timer_id);
            }
            matches
        };
        if !still_current {
            return;
        }
        if let Ok(payload) = Payload::json(&spec.payload) {
            let _ = kernel.emit(&spec.topic, payload).await;
        }
    })
}

impl PluginInstance for LocalTimerPlugin {
    fn icon(&self) -> Option<&'static str> {
        Some(include_str!("icons/timer_local.svg"))
    }

    fn describe(&self) -> Manifest {
        Manifest {
            id: PLUGIN_ID.to_owned(),
            version: VERSION.to_owned(),
            provides: vec![services::TIMER.to_owned()],
            requires: Vec::new(),
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service(services::TIMER)?;
            ctx.subscribe(topics::PLUGIN_DEACTIVATED)?;
            Ok(())
        })
    }

    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            self.cancel_all();
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            if service != services::TIMER {
                return Err(KernelError::ServiceNotFound(service.to_owned()));
            }
            match method {
                "schedule" => self.schedule(input),
                "cancel" => self.cancel(input),
                "cancel_owner" => self.cancel_owner(input),
                "sleep" => sleep(input).await,
                other => Err(KernelError::plugin(
                    "unknown_method",
                    format!("unknown timer method: {other}"),
                )),
            }
        })
    }

    fn on_event<'a>(
        &'a self,
        topic: &'a str,
        data: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            if topic == topics::PLUGIN_DEACTIVATED
                && let Ok(event) = data.parse_json::<DeactivatedEvent>()
            {
                self.cancel_owner_id(&event.plugin_id);
            }
            Ok(())
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    struct TickListener {
        id: String,
        topic: String,
        hits: Arc<Mutex<Vec<serde_json::Value>>>,
    }

    impl PluginInstance for TickListener {
        fn describe(&self) -> Manifest {
            Manifest {
                id: self.id.clone(),
                version: "0.1.0".to_owned(),
                provides: Vec::new(),
                requires: vec![services::TIMER.to_owned()],
            }
        }

        fn mount<'a>(
            &'a self,
            ctx: Context,
            _config: Payload,
        ) -> BoxFuture<'a, Result<(), KernelError>> {
            Box::pin(async move {
                ctx.subscribe(&self.topic)?;
                Ok(())
            })
        }

        fn on_event<'a>(
            &'a self,
            topic: &'a str,
            data: Payload,
        ) -> BoxFuture<'a, Result<(), KernelError>> {
            Box::pin(async move {
                if topic == self.topic {
                    let val: serde_json::Value = data.parse_json()?;
                    self.hits.lock().unwrap().push(val);
                }
                Ok(())
            })
        }
    }

    async fn schedule_tick(kernel: &Kernel, id: &str, delay_ms: u64, n: u32) -> ScheduleTimerRes {
        kernel
            .call_service(
                services::TIMER,
                "schedule",
                Payload::json(&ScheduleTimerReq {
                    timer_id: Some(id.to_owned()),
                    delay_ms,
                    topic: "test.tick".to_owned(),
                    payload: json!({ "n": n }),
                    owner_plugin_id: "test.owner".to_owned(),
                })
                .expect("payload"),
            )
            .await
            .expect("schedule")
            .parse_json()
            .expect("decode")
    }

    #[tokio::test]
    async fn timers_follow_batch_commit_and_rollback() {
        let kernel = Kernel::new();
        let timer = Arc::new(LocalTimerPlugin::new(kernel.clone()));
        kernel
            .register_plugin(timer.clone(), Payload::empty())
            .await
            .unwrap();
        schedule_tick(&kernel, "previous", 30000, 1).await;
        for commit in [false, true] {
            let stage = Arc::new(PluginStage::default());
            let owners = BTreeSet::from(["test.owner".to_owned()]);
            let publish_timer = timer.clone();
            let result = kernel
                .replace_batch(
                    Vec::new(),
                    stage.clone(),
                    async {
                        schedule_tick(&kernel, "candidate", 30000, 2).await;
                        assert!(!timer.timers.lock().unwrap().contains_key("candidate"));
                        if !commit {
                            return Err(KernelError::plugin("rollback", "invalid plugin"));
                        }
                        Ok(())
                    },
                    move || {
                        stage.timers.publish(&publish_timer, &owners);
                        Ok(())
                    },
                )
                .await;
            assert_eq!(result.is_ok(), commit);
            let active = timer.timers.lock().unwrap();
            assert_eq!(active.contains_key("previous"), !commit);
            assert_eq!(active.contains_key("candidate"), commit);
        }
        timer.cancel_all();
    }

    #[tokio::test]
    async fn timer_fires_cancels_and_auto_cleans_on_owner_unload() {
        let kernel = Kernel::new();
        kernel
            .register_plugin(
                Arc::new(LocalTimerPlugin::new(kernel.clone())),
                Payload::empty(),
            )
            .await
            .expect("mount timer");
        let hits = Arc::new(Mutex::new(Vec::new()));
        kernel
            .register_plugin(
                Arc::new(TickListener {
                    id: "test.owner".to_owned(),
                    topic: "test.tick".to_owned(),
                    hits: Arc::clone(&hits),
                }),
                Payload::empty(),
            )
            .await
            .expect("mount listener");

        let fired = schedule_tick(&kernel, "fast", 50, 1).await;
        assert_eq!(fired.timer_id, "fast");
        let _ = schedule_tick(&kernel, "cancelled", 80, 2).await;
        let cancel: CancelTimerRes = kernel
            .call_service(
                services::TIMER,
                "cancel",
                Payload::json(&CancelTimerReq {
                    timer_id: "cancelled".to_owned(),
                })
                .expect("payload"),
            )
            .await
            .expect("cancel")
            .parse_json()
            .expect("decode");
        assert!(cancel.cancelled);

        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(*hits.lock().unwrap(), vec![json!({ "n": 1 })]);

        let _ = schedule_tick(&kernel, "owned", 80, 3).await;
        kernel.unload("test.owner").await.expect("unload owner");
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(*hits.lock().unwrap(), vec![json!({ "n": 1 })]);
    }

    #[tokio::test]
    async fn timer_sleep_awaits_bounded_delay() {
        let kernel = Kernel::new();
        kernel
            .register_plugin(
                Arc::new(LocalTimerPlugin::new(kernel.clone())),
                Payload::empty(),
            )
            .await
            .expect("mount timer");
        let start = std::time::Instant::now();
        let res: serde_json::Value = kernel
            .call_service(
                services::TIMER,
                "sleep",
                Payload::json(&SleepReq { delay_ms: 25 }).expect("payload"),
            )
            .await
            .expect("sleep")
            .parse_json()
            .expect("decode");
        assert_eq!(res["slept_ms"], 25);
        assert!(start.elapsed() >= Duration::from_millis(20));
    }
}
