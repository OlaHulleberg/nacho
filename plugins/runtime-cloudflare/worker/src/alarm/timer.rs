use std::sync::Arc;

use nacho_contracts::{services, timer::*};
use nacho_kernel::{BoxFuture, Caller, Context, KernelError, Manifest, Payload, PluginInstance};

use super::schedule::{Schedule, Timer};
use super::{Owner, failure, now};

pub(crate) struct TimerPlugin(pub Arc<Owner>);

impl PluginInstance for TimerPlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "nacho.cf.timer".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            provides: vec![services::TIMER.into()],
            requires: Vec::new(),
        }
    }

    fn mount<'a>(&'a self, ctx: Context, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service(services::TIMER)?;
            Ok(())
        })
    }

    fn invoke_service_with_caller<'a>(
        &'a self,
        caller: &'a Caller,
        _: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            let owner = caller
                .plugin_id()
                .ok_or_else(|| failure("Timer requires a plugin owner"))?;
            self.0
                .transition
                .run(super::TRANSITION_LEASE_MS, async {
                    let mut schedule = self.0.load().await?;
                    let out = update(&mut schedule, owner, method, input)?;
                    self.0.save(&mut schedule).await?;
                    Ok(out)
                })
                .await
        })
    }
}

fn update(
    schedule: &mut Schedule,
    owner: &str,
    method: &str,
    input: Payload,
) -> Result<Payload, KernelError> {
    match method {
        "schedule" => {
            let mut request: ScheduleTimerReq = input.parse_json()?;
            if request.owner_plugin_id != owner || request.topic.trim().is_empty() {
                return Err(failure("Invalid timer request"));
            }
            let timer_id = request
                .timer_id
                .take()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("timer-{}", schedule.next_epoch()));
            let delay_ms = request.delay_ms.clamp(50, 86_400_000);
            let key = format!("{owner}/{timer_id}");
            if !schedule.timers.contains_key(&key)
                && schedule
                    .timers
                    .values()
                    .filter(|t| t.request.owner_plugin_id == owner)
                    .count()
                    >= 64
            {
                return Err(failure("Timer limit reached"));
            }
            schedule.timers.insert(
                key,
                Timer {
                    at: now() + delay_ms,
                    request,
                },
            );
            Payload::json(&ScheduleTimerRes { timer_id, delay_ms })
        }
        "cancel" => {
            let req: CancelTimerReq = input.parse_json()?;
            let cancelled = schedule
                .timers
                .remove(&format!("{owner}/{}", req.timer_id))
                .is_some();
            Payload::json(&CancelTimerRes { cancelled })
        }
        "cancel_owner" => {
            let req: CancelOwnerTimersReq = input.parse_json()?;
            if req.owner_plugin_id != owner {
                return Err(failure("Invalid timer owner"));
            }
            let before = schedule.timers.len();
            schedule
                .timers
                .retain(|_, t| t.request.owner_plugin_id != owner);
            Payload::json(&CancelOwnerTimersRes {
                cancelled: (before - schedule.timers.len()) as u32,
            })
        }
        _ => Err(failure("Unknown timer method")),
    }
}
