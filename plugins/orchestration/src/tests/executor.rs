use super::*;

use std::future::Future;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::task::{Context as TaskContext, Poll, Waker};

use nacho_contracts::agent::LoopPhase;
use nacho_contracts::orchestration::{DelegateTaskReq, DelegateTaskRes, TaskMode};
use nacho_kernel::{BoxFuture, Context, Kernel, KernelError, Manifest, Payload, PluginInstance};

use crate::{BackgroundExecutor, OrchestrationNativePlugin};

struct QueueExecutor {
    queue: Mutex<Vec<BoxFuture<'static, ()>>>,
    now: AtomicU64,
}

impl QueueExecutor {
    fn new(now: u64) -> Self {
        Self {
            queue: Mutex::new(Vec::new()),
            now: AtomicU64::new(now),
        }
    }

    fn queue_len(&self) -> usize {
        self.queue.lock().unwrap().len()
    }

    fn drain(&self) -> bool {
        let mut futures = std::mem::take(&mut *self.queue.lock().unwrap());
        let mut context = TaskContext::from_waker(Waker::noop());
        let mut idle_rounds = 0_usize;
        for _ in 0..20_000 {
            futures.extend(std::mem::take(&mut *self.queue.lock().unwrap()));
            if futures.is_empty() {
                return true;
            }
            let mut progress = false;
            let mut index = 0;
            while index < futures.len() {
                match futures[index].as_mut().poll(&mut context) {
                    Poll::Ready(()) => {
                        drop(futures.remove(index));
                        progress = true;
                    }
                    Poll::Pending => index += 1,
                }
            }
            if progress {
                idle_rounds = 0;
            } else {
                idle_rounds += 1;
                if idle_rounds > 64 {
                    return false;
                }
            }
        }
        false
    }
}

impl BackgroundExecutor for QueueExecutor {
    fn spawn(&self, fut: BoxFuture<'static, ()>) {
        self.queue.lock().unwrap().push(fut);
    }

    fn sleep_ms(&self, ms: u64) -> BoxFuture<'static, ()> {
        Box::pin(async move {
            let _ = ms;
        })
    }

    fn now_ms(&self) -> u64 {
        self.now.load(Ordering::SeqCst)
    }
}

struct KernelServices {
    fake: Arc<FakeHost>,
    started_children: AtomicUsize,
    child_turns: Mutex<usize>,
    parent_turns: AtomicUsize,
}

impl PluginInstance for KernelServices {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "test.executor.services".to_owned(),
            version: "1".to_owned(),
            requires: Vec::new(),
            provides: [
                services::STORAGE,
                services::SESSION,
                services::TOOLS,
                services::LOOP,
            ]
            .map(str::to_owned)
            .to_vec(),
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            for service in self.describe().provides {
                ctx.provide_service(service)?;
            }
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            let value = if input.body.is_empty() {
                Value::Null
            } else {
                input.parse_json::<Value>()?
            };
            let output = self.handle(service, method, value).await?;
            Payload::json(&output)
        })
    }
}

impl KernelServices {
    async fn handle(
        &self,
        service: &str,
        method: &str,
        input: Value,
    ) -> Result<Value, KernelError> {
        let result = match (service, method) {
            (services::STORAGE, _) => self.fake.handle_storage(method, input),
            (services::SESSION, _) => self.fake.handle_session(method, input),
            (services::TOOLS, _) => Ok(Value::Null),
            (services::LOOP, "run_turn") => self.concurrent_turn(input).await,
            (services::LOOP, _) => self.fake.handle_loop(method, input),
            _ => Err(HostError::new(
                "service_not_found",
                format!("not found: {service}"),
            )),
        };
        result.map_err(|error| KernelError::plugin(error.code, error.message))
    }

    async fn concurrent_turn(&self, input: Value) -> Result<Value, HostError> {
        let request: RunTurnReq = serde_json::from_value(input)
            .map_err(|error| HostError::new("deserialize", error.to_string()))?;
        let answer = if request.session_id.starts_with("sub-") {
            self.started_children.fetch_add(1, Ordering::SeqCst);
            wait_for_target(&self.started_children, 3).await;
            *self.child_turns.lock().unwrap() += 1;
            "child done".to_owned()
        } else {
            self.parent_turns.fetch_add(1, Ordering::SeqCst);
            "parent done".to_owned()
        };
        let response = TurnRes {
            session_id: request.session_id,
            turn_id: 1,
            step: 1,
            steps_executed: 1,
            phase: LoopPhase::Completed { answer },
        };
        serde_json::to_value(response).map_err(|error| HostError::new("serialize", error.to_string()))
    }
}

async fn wait_for_target(counter: &AtomicUsize, target: usize) {
    std::future::poll_fn(|_| {
        if counter.load(Ordering::SeqCst) >= target {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;
}

fn test_block_on<F: Future>(future: F) -> F::Output {
    let mut future = Box::pin(future);
    let mut context = TaskContext::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(value) = future.as_mut().poll(&mut context) {
            return value;
        }
        std::thread::yield_now();
    }
}

fn mount_kernel() -> (Kernel, Arc<FakeHost>, Arc<QueueExecutor>, Arc<KernelServices>) {
    let kernel = Kernel::new();
    let fake = Arc::new(FakeHost::default());
    let executor = Arc::new(QueueExecutor::new(1_700_000_000_000));
    let services = Arc::new(KernelServices {
        fake: Arc::clone(&fake),
        started_children: AtomicUsize::new(0),
        child_turns: Mutex::new(0),
        parent_turns: AtomicUsize::new(0),
    });
    test_block_on(kernel.register_plugin(services.clone(), Payload::empty())).unwrap();
    let plugin = Arc::new(OrchestrationNativePlugin::with_executor(
        executor.clone() as Arc<dyn BackgroundExecutor>,
    ));
    test_block_on(kernel.register_plugin(plugin, Payload::empty())).unwrap();
    (kernel, fake, executor, services)
}

async fn delegate_async(kernel: &Kernel, parent: &str, title: &str) -> DelegateTaskRes {
    let request = DelegateTaskReq {
        parent_session_id: parent.to_owned(),
        task: format!("Concurrent task {title}"),
        title: Some(title.to_owned()),
        role: TaskRole::Implementation,
        mode: TaskMode::Async,
        isolation: WorkspaceIsolation::Shared,
        provider_id: None,
        model: None,
        reasoning_effort: None,
        permission_mode: None,
        runtime_id: None,
    };
    let payload = kernel
        .call_service(
            services::ORCHESTRATION,
            "delegate_task",
            Payload::json(&request).unwrap(),
        )
        .await
        .unwrap();
    payload.parse_json().unwrap()
}

async fn call_three(kernel: &Kernel) -> Vec<DelegateTaskRes> {
    let mut results = Vec::new();
    for title in ["one", "two", "three"] {
        results.push(delegate_async(kernel, "root-conc", title).await);
    }
    results
}

#[test]
fn injected_background_executor_spawns_three_async_children_concurrently() {
    let (kernel, fake, executor, services) = mount_kernel();
    let results = test_block_on(call_three(&kernel));
    assert_eq!(results.len(), 3);
    assert!(results
        .iter()
        .all(|result| result.task.work_state == WorkState::Working));
    assert!(results
        .iter()
        .all(|result| result.next.contains("started asynchronously")));
    assert_eq!(executor.queue_len(), 3);
    assert!(executor.drain());
    assert_eq!(
        services.started_children.load(Ordering::SeqCst),
        3
    );
    assert_eq!(*services.child_turns.lock().unwrap(), 3);
    let tasks = run(crate::store::list_tasks(fake.as_ref())).unwrap();
    assert_eq!(tasks.len(), 3);
    assert!(tasks
        .iter()
        .all(|task| task.work_state == WorkState::ResultAvailable));
    assert!(tasks
        .iter()
        .all(|task| task.started_at_ms == Some(1_700_000_000_000)));
    assert!(tasks
        .iter()
        .all(|task| task.finished_at_ms == Some(1_700_000_000_000)));
    for result in results {
        let stored = run(crate::store::load_task(fake.as_ref(), &result.task.task_id))
            .unwrap()
            .unwrap();
        assert_eq!(stored.work_state, WorkState::ResultAvailable);
    }
}

#[test]
fn async_followup_to_completed_subagent_runs_turn_and_wakes_parent_again() {
    let (kernel, fake, executor, services) = mount_kernel();
    let results = test_block_on(async {
        let mut out = Vec::new();
        for title in ["one", "two", "three"] {
            out.push(delegate_async(&kernel, "root-followup", title).await);
        }
        out
    });
    assert!(executor.drain());
    let target = &results[0].task;
    let before_parent_turns = services.parent_turns.load(Ordering::SeqCst);
    let before_child_turns = *services.child_turns.lock().unwrap();
    let request = SendThreadReq {
        thread_id: target.child_session_id.clone(),
        message: "Please revise the result".to_owned(),
        mode: ThreadSendMode::Auto,
        wait: false,
    };
    let payload = test_block_on(kernel.call_service(
        services::ORCHESTRATION,
        "send_to_thread",
        Payload::json(&request).unwrap(),
    ))
    .unwrap();
    let sent: nacho_contracts::orchestration::SendThreadRes = payload.parse_json().unwrap();
    assert!(sent.dispatched);
    let pending = run(crate::store::load_task(fake.as_ref(), &target.task_id))
        .unwrap()
        .unwrap();
    assert_eq!(pending.work_state, WorkState::Working);
    assert!(!pending.delivered);
    assert!(pending.summary.is_none());
    assert!(executor.drain());
    let stored = run(crate::store::load_task(fake.as_ref(), &target.task_id))
        .unwrap()
        .unwrap();
    assert_eq!(stored.work_state, WorkState::ResultAvailable);
    assert!(stored.delivered);
    assert_eq!(stored.error, None);
    assert_eq!(
        *services.child_turns.lock().unwrap(),
        before_child_turns + 1
    );
    assert_eq!(
        services.parent_turns.load(Ordering::SeqCst),
        before_parent_turns + 1
    );
    assert!(run(crate::store::load_pending_wakeups(fake.as_ref(), "root-followup"))
        .unwrap()
        .is_empty());
}
