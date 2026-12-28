#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use std::collections::BTreeMap;

use nacho_contracts::timer::ScheduleTimerReq;
use serde::{Deserialize, Serialize};

pub(super) const MINUTE: u64 = 60_000;
pub(super) const MAX_OPERATION: u64 = 60 * MINUTE;

#[derive(Default, Deserialize, Serialize)]
pub(super) struct Schedule {
    pub revision: u64,
    epoch: u64,
    pub leases: BTreeMap<String, Lease>,
    pub timers: BTreeMap<String, Timer>,
    pub stopping: BTreeMap<String, u64>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Timer {
    pub at: u64,
    pub request: ScheduleTimerReq,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Ticket {
    pub vm: String,
    pub generation: u64,
    pub operation_id: u64,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Lease {
    pub scope: String,
    generation: u64,
    pub owner_epoch: u64,
    pub last_seen: u64,
    pub grant: Grant,
    pub renew_at: u64,
    pub idle_at: Option<u64>,
    holders: BTreeMap<u64, Holder>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Grant {
    pub archive_after: String,
    pub expires: u64,
}

#[derive(Deserialize, Serialize)]
struct Holder {
    #[serde(default)]
    created_at: u64,
    deadline: u64,
    attempt: Option<String>,
}

pub(super) struct TicketGuard<F: FnOnce(Ticket)> {
    cleanup: Option<(Ticket, F)>,
}

impl<F: FnOnce(Ticket)> TicketGuard<F> {
    pub fn new(ticket: Ticket, release: F) -> Self {
        Self {
            cleanup: Some((ticket, release)),
        }
    }

    pub fn disarm(mut self) {
        self.cleanup = None;
    }
}

impl<F: FnOnce(Ticket)> Drop for TicketGuard<F> {
    fn drop(&mut self) {
        if let Some((ticket, release)) = self.cleanup.take() {
            release(ticket);
        }
    }
}

impl Schedule {
    pub fn reserve_retirement(
        &self,
        gates: &crate::workspace_broker::SessionGates,
        vm: &str,
        epoch: u64,
        at: u64,
    ) -> Option<futures_util::lock::OwnedMutexGuard<()>> {
        let lease = self.leases.get(vm)?;
        if lease.owner_epoch != epoch
            || !lease.holders.is_empty()
            || lease.idle_at.is_none_or(|idle| idle > at)
        {
            return None;
        }
        gates.try_lock(vm)
    }

    pub fn blocks_stop(&mut self, vm: &str, scope: &str, now: u64) -> bool {
        self.leases.get_mut(vm).is_some_and(|lease| {
            lease.expire(now);
            lease.scope != scope || !lease.holders.is_empty()
        })
    }

    pub fn next_epoch(&mut self) -> u64 {
        self.epoch += 1;
        self.epoch
    }

    pub fn next_alarm(&self) -> Option<u64> {
        self.leases
            .values()
            .map(Lease::next_alarm)
            .chain(self.timers.values().map(|timer| timer.at))
            .chain(self.stopping.values().copied())
            .min()
    }

    pub fn acquire_at(
        &mut self,
        target: (String, String),
        deadline: u64,
        grant: Grant,
        now: u64,
    ) -> Ticket {
        let (vm, scope) = target;
        let operation_id = self.next_epoch();
        let lease = self.leases.entry(vm.clone()).or_insert_with(|| Lease {
            generation: operation_id,
            scope,
            owner_epoch: operation_id,
            last_seen: now,
            renew_at: grant.next_renewal(now),
            grant,
            idle_at: None,
            holders: BTreeMap::new(),
        });
        lease.idle_at = None;
        lease.holders.insert(
            operation_id,
            Holder {
                created_at: now,
                deadline,
                attempt: None,
            },
        );
        lease.last_seen = now;
        lease.owner_epoch = operation_id;
        Ticket {
            vm,
            generation: lease.generation,
            operation_id,
        }
    }

    #[cfg(target_arch = "wasm32")]
    pub fn acquire(&mut self, vm: String, scope: String, deadline: u64, grant: Grant) -> Ticket {
        self.acquire_at((vm, scope), deadline, grant, super::now())
    }

    pub fn finish(
        &mut self,
        ticket: &Ticket,
        pending: Option<String>,
        completed: Option<String>,
        now: u64,
    ) -> bool {
        let Some(lease) = self.leases.get_mut(&ticket.vm) else {
            return false;
        };
        if ticket.generation != lease.generation
            || !lease.holders.contains_key(&ticket.operation_id)
        {
            return false;
        }
        if let Some(attempt) = pending {
            if let Some(holder) = lease.holders.get_mut(&ticket.operation_id) {
                holder.attempt = Some(attempt);
            }
        } else {
            lease.holders.remove(&ticket.operation_id);
        }
        if let Some(attempt) = completed {
            lease
                .holders
                .retain(|_, h| h.attempt.as_ref() != Some(&attempt));
        }
        self.epoch += 1;
        lease.owner_epoch = self.epoch;
        lease.last_seen = now;
        lease.expire(now);
        true
    }
}

impl Lease {
    pub fn busy(&self, now: u64) -> bool {
        crate::busy::lease_busy(
            self.last_seen,
            self.holders.values().map(|h| h.deadline),
            now,
        )
    }

    pub fn next_alarm(&self) -> u64 {
        let active = self
            .holders
            .values()
            .map(|holder| holder.deadline)
            .fold(self.renew_at, u64::min);
        self.idle_at.map_or(active, |idle| idle.min(self.renew_at))
    }

    pub fn keep_alive(&mut self, now: u64) {
        self.idle_at = None;
        self.last_seen = self.last_seen.max(now);
    }

    pub fn expire(&mut self, now: u64) {
        self.expire_with_activity(now, false);
    }

    pub fn expire_with_activity(&mut self, now: u64, active_turn: bool) {
        let mut last_expiry = None;
        self.holders.retain(|_, holder| {
            if holder.deadline > now {
                return true;
            }
            last_expiry = last_expiry.max(Some(holder.deadline));
            false
        });
        if active_turn {
            self.idle_at = None;
            return;
        }
        if self.holders.is_empty() && self.idle_at.is_none() {
            self.idle_at = Some(last_expiry.unwrap_or(now).max(self.last_seen) + MINUTE);
        }
    }

    pub fn renewed(&mut self, grant: Grant, now: u64) {
        self.renew_at = grant.next_renewal(now);
        self.grant = grant;
    }
}

impl Grant {
    fn next_renewal(&self, now: u64) -> u64 {
        now + (self.expires.saturating_sub(now) / 2).clamp(1, MINUTE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_schedule() -> (Schedule, Ticket) {
        let mut schedule = Schedule::default();
        let grant = Grant {
            archive_after: "2099-01-01T00:00:00Z".into(),
            expires: 901_000,
        };
        let ticket = schedule.acquire_at(("vm-1".into(), "scope".into()), 61_000, grant, 1_000);
        (schedule, ticket)
    }

    #[test]
    fn idle_handoff_preserves_generation_and_excludes_activity() {
        let (mut s, t) = sample_schedule();
        let gates = crate::workspace_broker::SessionGates::default();
        assert!(s.finish(&t, None, None, 2000));
        let epoch = s.leases["vm-1"].owner_epoch;
        let guard = s.reserve_retirement(&gates, "vm-1", epoch, 70000);
        assert!(guard.is_some());
        assert!(gates.try_lock("vm-1").is_none());
        assert_eq!(s.leases["vm-1"].owner_epoch, epoch);
        drop(guard);
        s.acquire_at(
            ("vm-1".into(), "scope".into()),
            100000,
            s.leases["vm-1"].grant.clone(),
            71000,
        );
        assert!(s.reserve_retirement(&gates, "vm-1", epoch, 72000).is_none());
    }

    #[test]
    fn cancellation_releases_ticket_and_heartbeat_cannot_extend_orphan() {
        let (mut schedule, ticket) = sample_schedule();
        assert!(schedule.blocks_stop("vm-1", "scope", 2_000));
        drop(TicketGuard::new(ticket, |ticket| {
            assert!(schedule.finish(&ticket, None, None, 2_000));
        }));
        assert!(!schedule.blocks_stop("vm-1", "scope", 2_001));
        let (mut schedule, _) = sample_schedule();
        schedule.leases.get_mut("vm-1").unwrap().keep_alive(60_000);
        assert!(schedule.blocks_stop("vm-1", "scope", 60_999));
        assert!(!schedule.blocks_stop("vm-1", "scope", 61_000));
        assert!(schedule.blocks_stop("vm-1", "other", 61_001));
    }

    #[test]
    fn orphaned_holder_clears_busy_after_ttl_despite_alarm_renewals() {
        let mut schedule = Schedule::default();
        let grant = Grant {
            archive_after: "2099-01-01T00:00:00Z".into(),
            expires: 901_000,
        };
        let _ticket = schedule.acquire_at(
            ("vm-1".into(), "scope".into()),
            1_000 + MAX_OPERATION,
            grant.clone(),
            1_000,
        );
        let lease = schedule.leases.get_mut("vm-1").unwrap();
        assert!(lease.busy(1_000));
        lease.renewed(
            Grant {
                expires: 961_000,
                ..grant.clone()
            },
            61_000,
        );
        assert!(lease.busy(61_000));
        lease.renewed(
            Grant {
                expires: 1_021_000,
                ..grant
            },
            121_000,
        );
        assert!(!lease.busy(121_000));
        lease.keep_alive(121_000);
        assert!(lease.busy(121_000));
    }
}
