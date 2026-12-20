use std::collections::BTreeMap;

use nacho_contracts::timer::ScheduleTimerReq;
use serde::{Deserialize, Serialize};

pub(super) const MINUTE: u64 = 60_000;
pub(super) const MAX_OPERATION: u64 = 60 * MINUTE;
pub(super) const HOLDER_ACTIVE_GRACE_MS: u64 = 5 * MINUTE;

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
    deadline: u64,
    attempt: Option<String>,
}

impl Schedule {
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

    pub fn acquire(&mut self, vm: String, scope: String, deadline: u64, grant: Grant) -> Ticket {
        let now = super::now();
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
        crate::busy::lease_busy(self.last_seen, self.holders.values().map(|h| h.deadline), now)
    }

    pub fn next_alarm(&self) -> u64 {
        self.idle_at.unwrap_or_else(|| {
            self.holders
                .values()
                .map(|holder| holder.deadline)
                .fold(self.renew_at, u64::min)
        })
    }

    pub fn hold_active(&mut self, deadline: u64) {
        for holder in self.holders.values_mut() {
            holder.deadline = deadline;
        }
    }

    pub fn expire(&mut self, now: u64) {
        let mut last_expiry = None;
        self.holders.retain(|_, holder| {
            if holder.deadline > now {
                return true;
            }
            last_expiry = last_expiry.max(Some(holder.deadline));
            false
        });
        if self.holders.is_empty() && self.idle_at.is_none() {
            self.idle_at = Some(last_expiry.unwrap_or(now).max(self.last_seen) + MINUTE);
        }
    }

    pub fn renewed(&mut self, grant: Grant, now: u64) {
        self.last_seen = now;
        self.renew_at = grant.next_renewal(now);
        self.grant = grant;
    }
}

impl Grant {
    fn next_renewal(&self, now: u64) -> u64 {
        now + (self.expires.saturating_sub(now) / 2).clamp(1, MINUTE)
    }
}
