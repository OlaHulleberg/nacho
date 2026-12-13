mod boat;
mod bridge;
mod schedule;
mod timer;

use futures_util::future::try_join;
use nacho_acp_host_boat::LeaseLock;
use nacho_contracts::http::HttpResponse;
use nacho_contracts::timer::ScheduleTimerReq;
use nacho_kernel::KernelError;
use serde::{Deserialize, Serialize};
use worker::{Env, State, Storage, send::SendWrapper};

use boat::Connection;
use schedule::{Grant, MAX_OPERATION, MINUTE, Schedule, Ticket};
pub(crate) use timer::TimerPlugin;

pub(crate) const INTERNAL_PATH: &str = "/internal/lease";
const TRANSITION_LEASE_MS: u64 = 25_000;
const KEY: &str = "alarm-schedule-v1";

pub(crate) struct Owner {
    storage: SendWrapper<Storage>,
    transition: LeaseLock,
    env: Env,
    pool: bool,
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Command {
    Acquire {
        vm: String,
        scope: String,
        deadline: u64,
    },
    Finish {
        ticket: Ticket,
        pending: Option<String>,
        completed: Option<String>,
    },
    Stop {
        vm: String,
        scope: String,
    },
    Invalidate {
        vm: String,
        scope: String,
    },
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Reply {
    Acquired(Ticket, Grant),
    Stopped(HttpResponse),
    Done,
}

fn now() -> u64 {
    js_sys::Date::now() as u64
}

fn failure(message: &str) -> KernelError {
    KernelError::plugin("lease", message)
}

fn storage_error(err: worker::Error) -> KernelError {
    KernelError::plugin("alarm_storage", err.to_string())
}

impl Owner {
    pub fn new(state: &State, env: &Env, pool: bool) -> Self {
        Self {
            storage: SendWrapper::new(state.storage()),
            transition: LeaseLock::default(),
            env: env.clone(),
            pool,
        }
    }

    async fn load(&self) -> Result<Schedule, KernelError> {
        let saved = self
            .storage
            .get::<String>(KEY)
            .await
            .map_err(storage_error)?;
        let mut schedule: Schedule = match saved {
            Some(raw) => {
                serde_json::from_str(&raw).map_err(|_| failure("Invalid alarm schedule"))?
            }
            None => Schedule::default(),
        };
        schedule.stopping.retain(|_, deadline| *deadline > now());
        Ok(schedule)
    }

    pub(crate) async fn busy(&self) -> Result<bool, KernelError> {
        let schedule = self.load().await?;
        let now = now();
        Ok(schedule.leases.values().any(|lease| lease.busy(now)))
    }

    async fn save(&self, schedule: &mut Schedule) -> Result<(), KernelError> {
        if self.load().await?.revision != schedule.revision {
            return Err(failure("Superseded alarm transition"));
        }
        schedule.revision += 1;
        let raw = serde_json::to_string(schedule).map_err(|_| failure("Invalid alarm schedule"))?;
        let arm = async {
            match schedule.next_alarm() {
                Some(at) => {
                    self.storage
                        .set_alarm(at.saturating_sub(now()) as i64)
                        .await
                }
                None => self.storage.delete_alarm().await,
            }
        };
        try_join(self.storage.put(KEY, raw), arm)
            .await
            .map_err(storage_error)?;
        Ok(())
    }

    fn connection(&self, vm: &str, scope: &str) -> Result<Connection, KernelError> {
        if vm.is_empty()
            || !vm
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        {
            return Err(failure("Invalid VM identity"));
        }
        let cfg = Connection::load(&self.storage, &self.env, self.pool)?;
        if cfg.scope() != scope {
            return Err(failure("VM connection changed"));
        }
        Ok(cfg)
    }

    pub async fn hold_turn(&self) -> Result<serde_json::Value, KernelError> {
        let state = boat::read(&self.storage, "acp_host_boat", "vm_state")?;
        let vm = state["sandbox_id"]
            .as_str()
            .ok_or_else(|| failure("Missing VM binding"))?
            .to_owned();
        let scope = Connection::load(&self.storage, &self.env, true)?.scope();
        let reply = self
            .apply(Command::Acquire {
                vm,
                scope,
                deadline: now() + MAX_OPERATION,
            })
            .await?;
        let Reply::Acquired(ticket, _) = reply else {
            return Err(failure("Missing turn lease"));
        };
        Ok(serde_json::json!(ticket))
    }

    pub async fn apply(&self, command: Command) -> Result<Reply, KernelError> {
        self.transition
            .run(TRANSITION_LEASE_MS, self.apply_locked(command))
            .await
    }

    async fn apply_locked(&self, command: Command) -> Result<Reply, KernelError> {
        let mut schedule = self.load().await?;
        if let Command::Acquire { vm, .. }
        | Command::Stop { vm, .. }
        | Command::Invalidate { vm, .. } = &command
            && schedule.stopping.contains_key(vm)
        {
            return Err(failure("VM stop is still pending"));
        }
        let reply = match command {
            Command::Acquire {
                vm,
                scope,
                deadline,
            } => self.acquire(&mut schedule, vm, scope, deadline).await?,
            Command::Finish {
                ticket,
                pending,
                completed,
            } => {
                if !schedule.finish(&ticket, pending, completed, now()) {
                    return Ok(Reply::Done);
                }
                Reply::Done
            }
            Command::Stop { ref vm, ref scope } | Command::Invalidate { ref vm, ref scope } => {
                let cfg = self.connection(vm, scope)?;
                if schedule
                    .leases
                    .get(vm)
                    .is_some_and(|l| l.idle_at.is_none() || &l.scope != scope)
                {
                    return Err(failure("VM is in use"));
                }
                schedule.leases.remove(vm);
                if matches!(command, Command::Stop { .. }) {
                    return self.stop(&mut schedule, vm, cfg).await.map(Reply::Stopped);
                }
                Reply::Done
            }
        };
        self.save(&mut schedule).await?;
        Ok(reply)
    }

    async fn stop(
        &self,
        schedule: &mut Schedule,
        vm: &str,
        cfg: Connection,
    ) -> Result<HttpResponse, KernelError> {
        schedule.stopping.insert(vm.to_owned(), now() + MINUTE);
        self.save(schedule).await?;
        let response = cfg.stop(vm).await?;
        if (200..300).contains(&response.status) {
            schedule.stopping.remove(vm);
            self.save(schedule).await?;
        }
        Ok(response)
    }

    async fn acquire(
        &self,
        schedule: &mut Schedule,
        vm: String,
        scope: String,
        deadline: u64,
    ) -> Result<Reply, KernelError> {
        let cfg = self.connection(&vm, &scope)?;
        if deadline <= now() || deadline > now() + MAX_OPERATION {
            return Err(failure("Invalid operation deadline"));
        }
        let grant = match schedule.leases.get_mut(&vm) {
            Some(lease) if lease.scope != scope => return Err(failure("Stale VM binding")),
            Some(lease) if lease.renew_at > now() && lease.grant.expires > now() => {
                lease.grant.clone()
            }
            existing => {
                let grant = cfg.renew(&vm).await?;
                if let Some(lease) = existing {
                    lease.renewed(grant.clone(), now());
                }
                grant
            }
        };
        if deadline <= now() {
            return Err(failure("Operation expired before admission"));
        }
        let ticket = schedule.acquire(vm, scope, deadline, grant.clone());
        Ok(Reply::Acquired(ticket, grant))
    }

    pub async fn fire(&self) -> Result<Vec<ScheduleTimerReq>, KernelError> {
        let due = {
            let schedule = self.load().await?;
            schedule
                .leases
                .into_iter()
                .filter(|(_, lease)| lease.next_alarm() <= now())
                .map(|(vm, lease)| (vm, lease.owner_epoch))
                .collect::<Vec<_>>()
        };
        for (vm, epoch) in due {
            self.transition
                .run(TRANSITION_LEASE_MS, self.check(&vm, epoch))
                .await?;
        }
        self.transition
            .run(TRANSITION_LEASE_MS, self.take_timers())
            .await
    }

    async fn take_timers(&self) -> Result<Vec<ScheduleTimerReq>, KernelError> {
        let mut schedule = self.load().await?;
        let mut timers = Vec::new();
        schedule.timers.retain(|_, timer| {
            if timer.at > now() {
                return true;
            }
            timers.push(timer.request.clone());
            false
        });
        self.save(&mut schedule).await?;
        Ok(timers)
    }

    async fn check(&self, vm: &str, epoch: u64) -> Result<(), KernelError> {
        let mut schedule = self.load().await?;
        let next = schedule.next_epoch();
        let Some(lease) = schedule.leases.get_mut(vm) else {
            return Ok(());
        };
        if lease.owner_epoch != epoch || lease.next_alarm() > now() {
            return Ok(());
        }
        lease.expire(now());
        lease.owner_epoch = next;
        let cfg = self.connection(vm, &lease.scope);
        if let Some(idle) = lease.idle_at {
            if idle <= now() {
                schedule.leases.remove(vm);
                if let Ok(cfg) = cfg {
                    let response = self.stop(&mut schedule, vm, cfg).await?;
                    if !(200..300).contains(&response.status) {
                        worker::console_warn!("Idle stop unconfirmed, leaving VM to archive");
                    }
                    return Ok(());
                }
            }
        } else if lease.renew_at <= now() {
            lease.renew_at = now() + 10_000;
            self.save(&mut schedule).await?;
            if let Ok(cfg) = cfg
                && let Ok(grant) = cfg.renew(vm).await
                && let Some(lease) = schedule.leases.get_mut(vm)
            {
                lease.renewed(grant, now());
            } else {
                worker::console_warn!("VM renewal failed, retry scheduled");
            }
        }
        self.save(&mut schedule).await
    }
}
