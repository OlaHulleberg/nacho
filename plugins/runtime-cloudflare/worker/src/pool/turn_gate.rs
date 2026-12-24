use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use futures_channel::oneshot;

#[derive(Default)]
struct State {
    active: BTreeMap<String, u64>,
    drain_waiters: Vec<oneshot::Sender<()>>,
    barrier_waiters: Vec<oneshot::Sender<()>>,
}

#[derive(Clone, Default)]
pub(crate) struct TurnGate {
    state: Rc<RefCell<State>>,
}

impl State {
    fn prune(&mut self, now: u64) {
        self.active
            .retain(|_, seen| crate::busy::recent(Some(*seen), now));
    }

    fn wake_drain_if_idle(&mut self) {
        if self.active.is_empty() {
            for waiter in self.drain_waiters.drain(..) {
                let _ = waiter.send(());
            }
        }
    }
}

impl TurnGate {
    pub(crate) fn record_turn(&self, session_id: &str, now: u64) {
        let key = session_id.trim();
        if key.is_empty() {
            return;
        }
        let mut state = self.state.borrow_mut();
        state.prune(now);
        state.active.insert(key.to_owned(), now);
    }

    pub(crate) fn finish_turn(&self, session_id: &str, now: u64) -> bool {
        let mut state = self.state.borrow_mut();
        let key = session_id.trim();
        if !key.is_empty() {
            state.active.remove(key);
        }
        state.prune(now);
        state.wake_drain_if_idle();
        state.active.is_empty()
    }

    pub(crate) fn has_active_turns(&self, now: u64) -> bool {
        let mut state = self.state.borrow_mut();
        state.prune(now);
        state.wake_drain_if_idle();
        !state.active.is_empty()
    }

    pub(crate) fn is_session_active(&self, session_id: &str, now: u64) -> bool {
        let key = session_id.trim();
        if key.is_empty() {
            return false;
        }
        let mut state = self.state.borrow_mut();
        state.prune(now);
        state.wake_drain_if_idle();
        state.active.contains_key(key)
    }

    #[cfg(test)]
    pub(crate) fn active_count(&self, now: u64) -> usize {
        let mut state = self.state.borrow_mut();
        state.prune(now);
        state.wake_drain_if_idle();
        state.active.len()
    }

    pub(crate) fn subscribe_idle(&self, now: u64) -> Option<oneshot::Receiver<()>> {
        let mut state = self.state.borrow_mut();
        state.prune(now);
        if state.active.is_empty() {
            return None;
        }
        let (sender, receiver) = oneshot::channel();
        state.drain_waiters.push(sender);
        Some(receiver)
    }

    pub(crate) fn subscribe_barrier(&self) -> oneshot::Receiver<()> {
        let (sender, receiver) = oneshot::channel();
        self.state.borrow_mut().barrier_waiters.push(sender);
        receiver
    }

    pub(crate) fn wake_barrier(&self) {
        let waiters = std::mem::take(&mut self.state.borrow_mut().barrier_waiters);
        for waiter in waiters {
            let _ = waiter.send(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finish_turn_clears_busy_immediately_and_wakes_drain_waiter() {
        let gate = TurnGate::default();
        gate.record_turn("s1", 1_000);
        gate.record_turn("s2", 1_100);
        assert!(gate.has_active_turns(1_200));
        assert!(gate.is_session_active("s1", 1_200));
        assert!(!gate.is_session_active("s3", 1_200));
        assert_eq!(gate.active_count(1_200), 2);
        let mut waiter = gate.subscribe_idle(1_200).expect("waiter");
        assert!(!gate.finish_turn("s1", 1_300));
        assert_eq!(waiter.try_recv(), Ok(None));
        assert!(gate.finish_turn("s2", 1_400));
        assert!(!gate.has_active_turns(1_400));
        assert_eq!(waiter.try_recv(), Ok(Some(())));
        assert!(gate.subscribe_idle(1_400).is_none());
    }

    #[test]
    fn crashed_turn_expires_after_ttl_fallback() {
        let gate = TurnGate::default();
        gate.record_turn("s1", 1_000);
        let mut waiter = gate.subscribe_idle(1_000).expect("waiter");
        assert!(gate.has_active_turns(1_000 + crate::busy::TTL_MS - 1));
        assert!(!gate.has_active_turns(1_000 + crate::busy::TTL_MS));
        assert_eq!(waiter.try_recv(), Ok(Some(())));
    }

    #[test]
    fn barrier_waiters_wake_when_released() {
        let gate = TurnGate::default();
        let mut waiter = gate.subscribe_barrier();
        assert_eq!(waiter.try_recv(), Ok(None));
        gate.wake_barrier();
        assert_eq!(waiter.try_recv(), Ok(Some(())));
    }
}
