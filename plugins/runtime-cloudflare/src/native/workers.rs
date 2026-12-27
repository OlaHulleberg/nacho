use super::*;
use crate::profile_sync;
use nacho_contracts::topics;
use nacho_kernel::dispatch::in_plugin_scope;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
type Event = (String, Value);
type Lock = Arc<tokio::sync::Mutex<()>>;

pub(super) struct Workers {
    sync: mpsc::UnboundedSender<Event>,
    frames: mpsc::UnboundedSender<Event>,
    selection: watch::Sender<u64>,
    tasks: Vec<JoinHandle<()>>,
}

fn spawn_after_gate(
    mut gate: watch::Receiver<bool>,
    task: impl std::future::Future<Output = ()> + Send + 'static,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        if gate.wait_for(|open| *open).await.is_ok() {
            in_plugin_scope(ID, task).await;
        }
    })
}

impl Workers {
    pub(super) fn start(
        host: Arc<impl Host + Send + 'static>,
        lock: Lock,
        gate: watch::Receiver<bool>,
    ) -> Self {
        let (sync, events) = mpsc::unbounded_channel();
        let (frames, rx) = mpsc::unbounded_channel();
        let (selection, changes) = watch::channel(0);
        let active = Arc::new(AtomicBool::new(false));
        let tasks = vec![
            spawn_after_gate(
                gate.clone(),
                sync_loop(host.clone(), lock, events, active.clone()),
            ),
            spawn_after_gate(gate.clone(), selection::run(host.clone(), changes, active)),
            spawn_after_gate(gate, watch_loop(host, rx)),
        ];
        Self {
            sync,
            frames,
            selection,
            tasks,
        }
    }

    pub(super) fn route(&self, topic: &str, data: Payload) -> Result<(), KernelError> {
        let data = request_json(&data)?;
        if topic == topics::UI_UPDATED {
            let kind = data["kind"].as_str().unwrap_or_default();
            if matches!(kind, "state" | "retry_history")
                || (kind == "sync_pull" && data["selection"] == true)
            {
                self.selection.send_modify(|n| *n = n.wrapping_add(1));
            }
            if matches!(
                kind,
                "stream" | "exec_stream" | "status" | "sync_pull" | "retry_history"
            ) {
                return Ok(());
            }
        }
        let sender = if topic == profile_sync::watch_topic() {
            &self.frames
        } else {
            &self.sync
        };
        let _ = sender.send((topic.into(), data));
        Ok(())
    }

    pub(super) async fn stop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
        for task in self.tasks.drain(..) {
            let _ = task.await;
        }
    }
}

impl Drop for Workers {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

async fn watch_loop(host: Arc<impl Host + Send + 'static>, mut rx: mpsc::UnboundedReceiver<Event>) {
    while let Some((topic, data)) = rx.recv().await {
        let _ = api::handle_event(&*host, &topic, data).await;
    }
}

async fn sync_loop(
    host: Arc<impl Host + Send + 'static>,
    lock: Lock,
    mut events: mpsc::UnboundedReceiver<Event>,
    active: Arc<AtomicBool>,
) {
    while let Some((topic, data)) = events.recv().await {
        if topic == crate::pool::updates::REFRESH {
            let _ = crate::pool::updates::refresh(&*host, data).await;
            continue;
        }
        if topic == profile_sync::RECONCILE {
            defer_reconcile(&active).await;
        }
        let _guard = if profile_sync::serialized(&topic, &data) {
            Some(lock.lock().await)
        } else {
            None
        };
        let _ = api::handle_event(&*host, &topic, data).await;
    }
}

async fn defer_reconcile(active: &AtomicBool) {
    for _ in 0..30 {
        if !active.load(Ordering::Acquire) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn reconcile_waits_for_active_selection() {
    use std::time::Duration;
    let active = AtomicBool::new(true);
    let wait = || tokio::time::timeout(Duration::from_millis(20), defer_reconcile(&active));
    assert!(wait().await.is_err());
    active.store(false, Ordering::Release);
    assert!(wait().await.is_ok());
}

#[tokio::test]
async fn worker_does_not_poll_selection_before_first_frame() {
    let (gate, rx) = watch::channel(false);
    let started = Arc::new(AtomicBool::new(false));
    let seen = started.clone();
    let task = spawn_after_gate(rx, async move {
        seen.store(true, Ordering::Release);
    });
    tokio::task::yield_now().await;
    assert!(!started.load(Ordering::Acquire));
    gate.send_replace(true);
    task.await.unwrap();
    assert!(started.load(Ordering::Acquire));
}
