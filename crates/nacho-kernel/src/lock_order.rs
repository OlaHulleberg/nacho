use std::ops::{Deref, DerefMut};
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub(crate) enum LockRank {
    Registry = 1,
    #[cfg(test)]
    Secondary = 2,
}

#[cfg(debug_assertions)]
mod debug_tracking {
    use std::cell::RefCell;

    use super::LockRank;

    thread_local! {
        static HELD_RANKS: RefCell<Vec<LockRank>> = const { RefCell::new(Vec::new()) };
    }

    pub(crate) struct RankGuard {
        rank: LockRank,
    }

    impl RankGuard {
        pub(crate) fn acquire(rank: LockRank) -> Self {
            HELD_RANKS.with(|cell| {
                let mut held = cell.borrow_mut();
                if let Some(&top) = held.last() {
                    debug_assert!(
                        rank > top,
                        "kernel lock order violation: acquiring {rank:?} while holding {top:?}"
                    );
                }
                held.push(rank);
            });
            Self { rank }
        }
    }

    impl Drop for RankGuard {
        fn drop(&mut self) {
            HELD_RANKS.with(|cell| {
                let mut held = cell.borrow_mut();
                let popped = held.pop();
                debug_assert_eq!(popped, Some(self.rank));
            });
        }
    }
}

pub(crate) struct OrderedRwLock<T> {
    inner: RwLock<T>,
    #[cfg(debug_assertions)]
    rank: LockRank,
}

impl<T> OrderedRwLock<T> {
    pub(crate) fn new(value: T, rank: LockRank) -> Self {
        #[cfg(not(debug_assertions))]
        let _ = rank;
        Self {
            inner: RwLock::new(value),
            #[cfg(debug_assertions)]
            rank,
        }
    }

    pub(crate) fn read(&self) -> OrderedReadGuard<'_, T> {
        #[cfg(debug_assertions)]
        let rank = debug_tracking::RankGuard::acquire(self.rank);
        let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
        OrderedReadGuard {
            guard,
            #[cfg(debug_assertions)]
            _rank: rank,
        }
    }

    pub(crate) fn write(&self) -> OrderedWriteGuard<'_, T> {
        #[cfg(debug_assertions)]
        let rank = debug_tracking::RankGuard::acquire(self.rank);
        let guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        OrderedWriteGuard {
            guard,
            #[cfg(debug_assertions)]
            _rank: rank,
        }
    }
}

pub(crate) struct OrderedReadGuard<'a, T> {
    guard: RwLockReadGuard<'a, T>,
    #[cfg(debug_assertions)]
    _rank: debug_tracking::RankGuard,
}

impl<T> Deref for OrderedReadGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

pub(crate) struct OrderedWriteGuard<'a, T> {
    guard: RwLockWriteGuard<'a, T>,
    #[cfg(debug_assertions)]
    _rank: debug_tracking::RankGuard,
}

impl<T> Deref for OrderedWriteGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl<T> DerefMut for OrderedWriteGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.guard
    }
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use super::{LockRank, OrderedRwLock};

    #[test]
    fn ascending_lock_order_succeeds() {
        let first = OrderedRwLock::new(1_u32, LockRank::Registry);
        let second = OrderedRwLock::new(2_u32, LockRank::Secondary);
        let g1 = first.read();
        let g2 = second.write();
        assert_eq!(*g1 + *g2, 3);
    }

    #[test]
    #[should_panic(expected = "kernel lock order violation")]
    fn same_lock_reentry_panics_in_debug() {
        let lock = OrderedRwLock::new(1_u32, LockRank::Registry);
        let _first = lock.read();
        let _second = lock.read();
    }

    #[test]
    #[should_panic(expected = "kernel lock order violation")]
    fn descending_lock_order_panics_in_debug() {
        let first = OrderedRwLock::new(1_u32, LockRank::Registry);
        let second = OrderedRwLock::new(2_u32, LockRank::Secondary);
        let _high = second.read();
        let _low = first.read();
    }
}
