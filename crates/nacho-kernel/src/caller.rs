use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context as TaskContext, Poll};

use crate::plugin::BoxFuture;

thread_local! {
    static ACTIVE_CALLER: RefCell<Option<String>> = const { RefCell::new(None) };
}

pub fn current_caller_id() -> Option<String> {
    ACTIVE_CALLER.with(|slot| slot.borrow().clone())
}

struct ActiveCallerGuard {
    previous: Option<String>,
}

impl ActiveCallerGuard {
    fn enter(caller: Option<String>) -> Self {
        let previous = ACTIVE_CALLER.with(|slot| slot.replace(caller));
        Self { previous }
    }
}

impl Drop for ActiveCallerGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        ACTIVE_CALLER.with(|slot| {
            *slot.borrow_mut() = previous;
        });
    }
}

pub(crate) struct CallerScopeFuture<'a, T> {
    caller: Option<String>,
    future: BoxFuture<'a, T>,
}

pub(crate) fn run_with_caller<'a, T, F>(
    caller: Option<&str>,
    build: F,
) -> CallerScopeFuture<'a, T>
where
    F: FnOnce() -> BoxFuture<'a, T>,
{
    let owned = caller.map(str::to_owned);
    let future = {
        let _guard = ActiveCallerGuard::enter(owned.clone());
        build()
    };
    CallerScopeFuture {
        caller: owned,
        future,
    }
}

impl<T> Future for CallerScopeFuture<'_, T> {
    type Output = T;

    fn poll(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Self::Output> {
        let _guard = ActiveCallerGuard::enter(self.caller.clone());
        self.future.as_mut().poll(cx)
    }
}
