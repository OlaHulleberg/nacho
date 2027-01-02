use std::cell::RefCell;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

use nacho_kernel::KernelError;

use crate::plugin_proxy::WirePayload;

pub(super) type Reply = Result<WirePayload, KernelError>;

struct Slot {
    connection: String,
    reply: Option<Reply>,
    waker: Option<Waker>,
}

impl Slot {
    fn settle(&mut self, reply: Reply) -> Option<Waker> {
        self.reply.get_or_insert(reply);
        self.waker.take()
    }
}

thread_local! {
    static PENDING: RefCell<HashMap<String, Slot>> = RefCell::default();
}

pub(super) fn offline() -> KernelError {
    KernelError::plugin("device_offline", "The plugin device is not connected")
}

pub(super) struct Waiter(String);

impl Waiter {
    pub(super) fn new(id: String, connection: String) -> Self {
        let slot = Slot {
            connection,
            reply: None,
            waker: None,
        };
        PENDING.with_borrow_mut(|pending| pending.insert(id.clone(), slot));
        Self(id)
    }
}

impl Future for Waiter {
    type Output = Reply;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Reply> {
        PENDING.with_borrow_mut(|pending| {
            let Some(slot) = pending.get_mut(&self.0) else {
                return Poll::Ready(Err(offline()));
            };
            if let Some(reply) = slot.reply.take() {
                return Poll::Ready(reply);
            }
            slot.waker = Some(cx.waker().clone());
            Poll::Pending
        })
    }
}

impl Drop for Waiter {
    fn drop(&mut self) {
        PENDING.with_borrow_mut(|pending| pending.remove(&self.0));
    }
}

pub(super) fn resolve(connection: &str, id: &str, reply: Reply) {
    let waker = PENDING.with_borrow_mut(|pending| {
        pending
            .get_mut(id)
            .filter(|slot| slot.connection == connection)
            .and_then(|slot| slot.settle(reply))
    });
    if let Some(waker) = waker {
        waker.wake();
    }
}

pub(super) fn disconnect(connection: &str) {
    let wakers: Vec<Waker> = PENDING.with_borrow_mut(|pending| {
        pending
            .values_mut()
            .filter(|slot| slot.connection == connection)
            .filter_map(|slot| slot.settle(Err(offline())))
            .collect()
    });
    wakers.into_iter().for_each(Waker::wake);
}
