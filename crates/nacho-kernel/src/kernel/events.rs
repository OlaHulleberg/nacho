use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use tokio::sync::watch;
use tokio::task::AbortHandle;

use crate::dispatch::{DEFAULT_STANDARD_TIMEOUT, in_plugin_scope};
use crate::{Payload, PluginInstance};

const CAPACITY: usize = 256;

pub(super) struct Pending(watch::Sender<usize>);

impl Default for Pending {
    fn default() -> Self {
        Self(watch::Sender::new(0))
    }
}

impl Pending {
    pub(super) async fn wait(&self) {
        let _ = self.0.subscribe().wait_for(|n| *n == 0).await;
    }
}

struct Event {
    topic: String,
    data: Payload,
    pending: watch::Sender<usize>,
}

impl Drop for Event {
    fn drop(&mut self) {
        self.pending.send_modify(|n| *n -= 1);
    }
}

#[derive(Default)]
struct State {
    queue: VecDeque<Event>,
    worker: Option<AbortHandle>,
    closed: bool,
}

#[derive(Default)]
pub(crate) struct Mailbox(Mutex<State>);

struct WorkerGuard<'a> {
    mailbox: &'a Arc<Mailbox>,
    instance: &'a Arc<dyn PluginInstance>,
}

impl Drop for WorkerGuard<'_> {
    fn drop(&mut self) {
        let mut state = self.mailbox.0.lock().unwrap_or_else(|e| e.into_inner());
        state.worker = None;
        if !state.closed && !state.queue.is_empty() {
            let task = tokio::spawn(self.mailbox.clone().run(self.instance.clone()));
            state.worker = Some(task.abort_handle());
        }
    }
}

impl Mailbox {
    pub(super) fn close(&self) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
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
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return true;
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
        pending.0.send_modify(|n| *n += 1);
        if state.queue.len() == CAPACITY {
            state.queue.pop_front();
        }
        state.queue.push_back(Event {
            topic: topic.into(),
            data: data.clone(),
            pending: pending.0.clone(),
        });
        if state.worker.is_none() {
            let task = runtime.spawn(self.clone().run(instance.clone()));
            state.worker = Some(task.abort_handle());
        }
        true
    }

    fn next(&self) -> Option<Event> {
        self.0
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
        let id = instance.describe().id;
        while let Some(mut event) = self.next() {
            let topic = &event.topic;
            let handler =
                instance.on_event(topic, std::mem::replace(&mut event.data, Payload::empty()));
            let call = in_plugin_scope(&id, handler);
            match tokio::time::timeout(DEFAULT_STANDARD_TIMEOUT, call).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => tracing::warn!(topic, %error, "subscriber failed"),
                Err(_) => tracing::warn!(topic, "subscriber timed out"),
            }
        }
    }
}
