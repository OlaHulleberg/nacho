use std::collections::VecDeque;
use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll};
use tokio::sync::Notify;
use tokio::task::AbortHandle;
use tokio::time::{Sleep, sleep};

use crate::dispatch::{DEFAULT_STANDARD_TIMEOUT, in_plugin_scope};
use crate::{Payload, PluginInstance};

const CAPACITY: usize = 256;

#[derive(Default)]
struct PendingInner {
    count: AtomicUsize,
    idle: Notify,
}

#[derive(Default)]
pub(super) struct Pending(Arc<PendingInner>);

impl Pending {
    pub(super) async fn wait(&self) {
        loop {
            let notified = self.0.idle.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.0.count.load(Ordering::Acquire) == 0 {
                return;
            }
            notified.await;
        }
    }
}

struct LazyTimeout<'a, F> {
    inner: Pin<&'a mut F>,
    sleep: Option<Pin<Box<Sleep>>>,
}

impl<F: Future> Future for LazyTimeout<'_, F> {
    type Output = Result<F::Output, ()>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Self::Output> {
        if let Poll::Ready(output) = self.inner.as_mut().poll(cx) {
            return Poll::Ready(Ok(output));
        }
        let timer = self
            .sleep
            .get_or_insert_with(|| Box::pin(sleep(DEFAULT_STANDARD_TIMEOUT)));
        if timer.as_mut().poll(cx).is_ready() {
            Poll::Ready(Err(()))
        } else {
            Poll::Pending
        }
    }
}

struct Event {
    topic: String,
    data: Payload,
    pending: Arc<PendingInner>,
}

impl Drop for Event {
    fn drop(&mut self) {
        if self.pending.count.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.pending.idle.notify_waiters();
        }
    }
}

#[derive(Default)]
struct State {
    queue: VecDeque<Event>,
    worker: Option<AbortHandle>,
    closed: bool,
}

pub(crate) struct Mailbox {
    plugin_id: String,
    state: Mutex<State>,
}

struct WorkerGuard<'a> {
    mailbox: &'a Arc<Mailbox>,
    instance: &'a Arc<dyn PluginInstance>,
}

impl Drop for WorkerGuard<'_> {
    fn drop(&mut self) {
        let mut state = self.mailbox.state.lock().unwrap_or_else(|e| e.into_inner());
        state.worker = None;
        if !state.closed && !state.queue.is_empty() {
            let task = tokio::spawn(self.mailbox.clone().run(self.instance.clone()));
            state.worker = Some(task.abort_handle());
        }
    }
}

impl Mailbox {
    pub(super) fn new(plugin_id: String) -> Self {
        Self {
            plugin_id,
            state: Mutex::new(State::default()),
        }
    }

    pub(super) fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.closed = true;
        state.queue.clear();
        if let Some(worker) = state.worker.take() {
            worker.abort();
        }
    }

    pub(super) fn enqueue(
        self: &Arc<Self>,
        pending: &Pending,
        instance: &Arc<dyn PluginInstance>,
        topic: &str,
        data: &Payload,
    ) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return true;
        }
        if state.queue.is_empty() && state.worker.is_none() {
            let handled = catch_unwind(AssertUnwindSafe(|| {
                instance.try_on_event_sync(topic, data)
            }));
            if matches!(handled, Ok(true)) {
                return true;
            }
            if handled.is_err() {
                tracing::warn!(topic, "subscriber panicked");
                return true;
            }
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return false;
        };
        if state
            .queue
            .back()
            .is_some_and(|e| e.topic == topic && e.data == *data)
        {
            return true;
        }
        pending.0.count.fetch_add(1, Ordering::AcqRel);
        if state.queue.len() == CAPACITY {
            state.queue.pop_front();
        }
        state.queue.push_back(Event {
            topic: topic.into(),
            data: data.clone(),
            pending: Arc::clone(&pending.0),
        });
        if state.worker.is_none() {
            let task = runtime.spawn(self.clone().run(instance.clone()));
            state.worker = Some(task.abort_handle());
        }
        true
    }

    fn next(&self) -> Option<Event> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .queue
            .pop_front()
    }

    async fn run(self: Arc<Self>, instance: Arc<dyn PluginInstance>) {
        let _guard = WorkerGuard {
            mailbox: &self,
            instance: &instance,
        };
        while let Some(mut event) = self.next() {
            let topic = &event.topic;
            let handler =
                instance.on_event(topic, std::mem::replace(&mut event.data, Payload::empty()));
            let call = std::pin::pin!(in_plugin_scope(&self.plugin_id, handler));
            match (LazyTimeout { inner: call, sleep: None }).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => tracing::warn!(topic, %error, "subscriber failed"),
                Err(()) => tracing::warn!(topic, "subscriber timed out"),
            }
        }
    }
}
