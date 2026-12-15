#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use nacho_kernel::{
    BoxFuture, CallClass, Caller, CallerPolicy, Context, DispatchPolicy, Kernel, KernelError,
    Manifest, Payload, PluginInstance, PluginQueuePolicy,
};
use tokio::sync::Notify;

struct DropFlag(Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

struct ControlledPlugin {
    id: String,
    service: String,
    gate: Arc<Notify>,
    entered: Arc<AtomicUsize>,
    dropped: Arc<AtomicBool>,
    max_concurrency: Option<usize>,
}

impl ControlledPlugin {
    fn new(id: &str, service: &str, max_concurrency: Option<usize>) -> Self {
        Self {
            id: id.to_owned(),
            service: service.to_owned(),
            gate: Arc::new(Notify::new()),
            entered: Arc::new(AtomicUsize::new(0)),
            dropped: Arc::new(AtomicBool::new(false)),
            max_concurrency,
        }
    }
}

impl PluginInstance for ControlledPlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: self.id.clone(),
            version: "0.1.0".to_owned(),
            provides: vec![self.service.clone()],
            requires: Vec::new(),
        }
    }

    fn max_concurrency(&self) -> Option<usize> {
        self.max_concurrency
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service(self.service.clone())?;
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        _service: &'a str,
        method: &'a str,
        _input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        let gate = Arc::clone(&self.gate);
        let entered = Arc::clone(&self.entered);
        let dropped = Arc::clone(&self.dropped);
        let method = method.to_owned();
        Box::pin(async move {
            match method.as_str() {
                "fast" => Payload::json(&"ok"),
                "sleep_120ms" => {
                    tokio::time::sleep(Duration::from_millis(120)).await;
                    Payload::json(&"slept")
                }
                "wait_gate" => {
                    let _flag = DropFlag(dropped);
                    entered.fetch_add(1, Ordering::SeqCst);
                    gate.notified().await;
                    Payload::json(&"released")
                }
                "hang" => {
                    let _flag = DropFlag(dropped);
                    entered.fetch_add(1, Ordering::SeqCst);
                    std::future::pending::<()>().await;
                    Payload::json(&"unreachable")
                }
                other => Err(KernelError::plugin("unknown_method", other)),
            }
        })
    }
}

struct CallerPlugin {
    name: String,
    target_service: String,
    ctx: std::sync::Mutex<Option<Context>>,
}

impl CallerPlugin {
    fn new(target_service: &str) -> Self {
        Self {
            name: "caller".to_owned(),
            target_service: target_service.to_owned(),
            ctx: std::sync::Mutex::new(None),
        }
    }
}

impl PluginInstance for CallerPlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: format!("test.{}", self.name),
            version: "0.1.0".to_owned(),
            provides: vec![format!("service.{}", self.name)],
            requires: vec![self.target_service.clone()],
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service(format!("service.{}", self.name))?;
            *self.ctx.lock().unwrap() = Some(ctx);
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        _service: &'a str,
        method: &'a str,
        _input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        let target = self.target_service.clone();
        let method = method.to_owned();
        Box::pin(async move {
            let ctx = self.ctx.lock().unwrap().clone().unwrap();
            match ctx.call_service(&target, &method, Payload::empty()).await {
                Ok(payload) => Ok(payload),
                Err(KernelError::CallTimeout { .. }) => Payload::json(&"degraded_timeout"),
                Err(other) => Err(other),
            }
        })
    }
}

fn sample_policy() -> DispatchPolicy {
    DispatchPolicy::default()
        .with_class_timeout(CallClass::Interactive, Some(Duration::from_millis(200)))
        .with_class_timeout(CallClass::Standard, Some(Duration::from_secs(2)))
        .with_default_method_class("render_ui", CallClass::Interactive)
        .with_service_class("service.http", CallClass::LongRunning)
        .with_method_class("service.http", "request_stream", CallClass::Stream)
        .with_service_timeout("service.custom", Some(Duration::from_millis(750)))
        .with_method_timeout(
            "service.custom",
            "special",
            Some(Duration::from_millis(125)),
        )
        .with_default_queue(PluginQueuePolicy {
            max_in_flight: 8,
            max_queued: 4,
        })
}

#[test]
fn policy_resolution_respects_precedence_and_queue_bounds() {
    let policy = sample_policy();
    assert_eq!(
        policy.resolve_timeout("service.any_ui", "render_ui"),
        Some(Duration::from_millis(200))
    );
    assert_eq!(policy.resolve_timeout("service.http", "request_stream"), None);
    assert_eq!(
        policy.resolve_timeout("service.http", "request"),
        policy.long_running_timeout
    );
    assert_eq!(
        policy.resolve_timeout("service.custom", "other"),
        Some(Duration::from_millis(750))
    );
    assert_eq!(
        policy.resolve_timeout("service.custom", "special"),
        Some(Duration::from_millis(125))
    );
    assert_eq!(
        policy.resolve_timeout("service.other", "ping"),
        Some(Duration::from_secs(2))
    );
    assert_eq!(
        policy.resolve_queue("p1", Some(1)),
        PluginQueuePolicy {
            max_in_flight: 1,
            max_queued: 4,
        }
    );
    assert_eq!(
        policy.resolve_queue("p1", None),
        PluginQueuePolicy {
            max_in_flight: 8,
            max_queued: 4,
        }
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slow_call_times_out_and_aborts_worker_task() {
    let policy = DispatchPolicy::default()
        .with_class_timeout(CallClass::Standard, Some(Duration::from_millis(60)));
    let kernel = Kernel::with_policy(policy);
    let slow = Arc::new(ControlledPlugin::new("test.slow", "service.slow", None));
    kernel
        .register_plugin(Arc::clone(&slow) as Arc<dyn PluginInstance>, Payload::empty())
        .await
        .unwrap();

    let started = Instant::now();
    let err = kernel
        .call_service("service.slow", "hang", Payload::empty())
        .await
        .unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(
        err,
        KernelError::CallTimeout {
            service: "service.slow".to_owned(),
            method: "hang".to_owned(),
            timeout_ms: 60,
        }
    );

    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(slow.dropped.load(Ordering::SeqCst));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plugin_to_plugin_timeout_degrades_cleanly() {
    let policy = DispatchPolicy::default()
        .with_method_timeout("service.slow", "hang", Some(Duration::from_millis(50)))
        .with_service_timeout("service.caller", Some(Duration::from_secs(2)));
    let kernel = Kernel::with_policy(policy);
    let slow = Arc::new(ControlledPlugin::new("test.slow", "service.slow", None));
    let caller = Arc::new(CallerPlugin::new("service.slow"));
    kernel.register_plugin(slow, Payload::empty()).await.unwrap();
    kernel
        .register_plugin(caller, Payload::empty())
        .await
        .unwrap();

    let res: String = kernel
        .call_service("service.caller", "hang", Payload::empty())
        .await
        .unwrap()
        .parse_json()
        .unwrap();
    assert_eq!(res, "degraded_timeout");
}

async fn chain_timeout(class: CallClass, root: Duration, leaf: Option<Duration>) -> Duration {
    let policy = DispatchPolicy::default()
        .with_service_class("service.hop0", class)
        .with_class_timeout(class, Some(root))
        .with_service_timeout("service.hop8", leaf);
    let kernel = Kernel::with_policy(policy);
    let slow = Arc::new(ControlledPlugin::new("test.slow", "service.hop8", None));
    kernel
        .register_plugin(slow.clone(), Payload::empty())
        .await
        .unwrap();
    for hop in (0..8).rev() {
        let caller = CallerPlugin {
            name: format!("hop{hop}"),
            ..CallerPlugin::new(&format!("service.hop{}", hop + 1))
        };
        kernel
            .register_plugin(Arc::new(caller), Payload::empty())
            .await
            .unwrap();
    }

    let start = tokio::time::Instant::now();
    let result: String = kernel
        .call_service("service.hop0", "hang", Payload::empty())
        .await
        .unwrap()
        .parse_json()
        .unwrap();
    assert_eq!(result, "degraded_timeout");
    assert_eq!(slow.entered.load(Ordering::SeqCst), 1);
    start.elapsed()
}

#[tokio::test(start_paused = true)]
async fn eight_interactive_hops_preserve_budget_and_time_out_before_parent() {
    for root in [Duration::from_secs(5), Duration::from_secs(10)] {
        let elapsed = chain_timeout(CallClass::Interactive, root, None).await;
        assert!(elapsed > root - Duration::from_secs(1));
        assert!(elapsed < root - Duration::from_millis(700));
    }
}

#[tokio::test(start_paused = true)]
async fn interactive_chain_respects_tighter_leaf_timeout() {
    let limit = Duration::from_millis(50);
    let elapsed = chain_timeout(CallClass::Interactive, Duration::from_secs(5), Some(limit)).await;
    assert!(elapsed >= limit && elapsed < Duration::from_millis(60));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stream_class_bypasses_standard_timeout() {
    let policy = DispatchPolicy::default()
        .with_class_timeout(CallClass::Standard, Some(Duration::from_millis(40)))
        .with_method_class("service.io", "sleep_120ms", CallClass::Stream);
    let kernel = Kernel::with_policy(policy);
    let io = Arc::new(ControlledPlugin::new("test.io", "service.io", None));
    let other = Arc::new(ControlledPlugin::new("test.other", "service.other", None));
    kernel.register_plugin(io, Payload::empty()).await.unwrap();
    kernel
        .register_plugin(other, Payload::empty())
        .await
        .unwrap();

    let stream_res: String = kernel
        .call_service("service.io", "sleep_120ms", Payload::empty())
        .await
        .unwrap()
        .parse_json()
        .unwrap();
    assert_eq!(stream_res, "slept");

    let std_err = kernel
        .call_service("service.other", "sleep_120ms", Payload::empty())
        .await
        .unwrap_err();
    assert!(matches!(std_err, KernelError::CallTimeout { .. }));
}

async fn wait_entered(plugin: &ControlledPlugin) {
    while plugin.entered.load(Ordering::SeqCst) == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn assert_healthy_fast_calls(kernel: &Kernel, count: usize) {
    let started = Instant::now();
    for _ in 0..count {
        let out: String = kernel
            .call_service("service.healthy", "fast", Payload::empty())
            .await
            .unwrap()
            .parse_json()
            .unwrap();
        assert_eq!(out, "ok");
    }
    assert!(started.elapsed() < Duration::from_millis(500));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bounded_queue_applies_backpressure_and_isolates_healthy_plugins() {
    let policy = DispatchPolicy::default()
        .with_class_timeout(CallClass::Standard, Some(Duration::from_secs(5)))
        .with_default_queue(PluginQueuePolicy {
            max_in_flight: 1,
            max_queued: 1,
        });
    let kernel = Kernel::with_policy(policy);
    let stalled = Arc::new(ControlledPlugin::new("test.stalled", "service.stalled", Some(1)));
    let healthy = Arc::new(ControlledPlugin::new("test.healthy", "service.healthy", None));
    kernel
        .register_plugin(
            Arc::clone(&stalled) as Arc<dyn PluginInstance>,
            Payload::empty(),
        )
        .await
        .unwrap();
    kernel.register_plugin(healthy, Payload::empty()).await.unwrap();

    let k1 = kernel.clone();
    let call_1 = tokio::spawn(async move {
        k1.call_service("service.stalled", "wait_gate", Payload::empty())
            .await
    });
    wait_entered(&stalled).await;

    let k2 = kernel.clone();
    let call_2 = tokio::spawn(async move {
        k2.call_service("service.stalled", "fast", Payload::empty())
            .await
    });
    tokio::time::sleep(Duration::from_millis(20)).await;

    let overload = kernel
        .call_service("service.stalled", "fast", Payload::empty())
        .await
        .unwrap_err();
    assert_eq!(
        overload,
        KernelError::PluginOverloaded {
            plugin: "test.stalled".to_owned(),
            service: "service.stalled".to_owned(),
            method: "fast".to_owned(),
        }
    );

    assert_healthy_fast_calls(&kernel, 8).await;

    stalled.gate.notify_one();
    assert!(call_1.await.unwrap().is_ok());
    assert!(call_2.await.unwrap().is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queued_call_timeout_releases_queue_capacity() {
    let policy = DispatchPolicy::default()
        .with_method_class("service.slow", "wait_gate", CallClass::Stream)
        .with_method_timeout("service.slow", "fast", Some(Duration::from_millis(45)))
        .with_default_queue(PluginQueuePolicy {
            max_in_flight: 1,
            max_queued: 1,
        });
    let kernel = Kernel::with_policy(policy);
    let slow = Arc::new(ControlledPlugin::new("test.slow", "service.slow", Some(1)));
    kernel
        .register_plugin(Arc::clone(&slow) as Arc<dyn PluginInstance>, Payload::empty())
        .await
        .unwrap();

    let k1 = kernel.clone();
    let hold = tokio::spawn(async move {
        k1.call_service("service.slow", "wait_gate", Payload::empty())
            .await
    });
    while slow.entered.load(Ordering::SeqCst) == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let err_first = kernel
        .call_service("service.slow", "fast", Payload::empty())
        .await
        .unwrap_err();
    assert!(matches!(err_first, KernelError::CallTimeout { .. }));

    let err_second = kernel
        .call_service("service.slow", "fast", Payload::empty())
        .await
        .unwrap_err();
    assert!(matches!(err_second, KernelError::CallTimeout { .. }));

    slow.gate.notify_one();
    assert!(hold.await.unwrap().is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reloading_stalled_plugin_installs_fresh_lane() {
    let policy = DispatchPolicy::default()
        .with_method_class("service.swap", "hang", CallClass::Stream)
        .with_default_queue(PluginQueuePolicy {
            max_in_flight: 1,
            max_queued: 0,
        });
    let kernel = Kernel::with_policy(policy);
    let v1 = Arc::new(ControlledPlugin::new("test.swap", "service.swap", Some(1)));
    kernel
        .register_plugin(Arc::clone(&v1) as Arc<dyn PluginInstance>, Payload::empty())
        .await
        .unwrap();

    let k1 = kernel.clone();
    let stuck = tokio::spawn(async move {
        k1.call_service("service.swap", "hang", Payload::empty())
            .await
    });
    while v1.entered.load(Ordering::SeqCst) == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let err = kernel
        .call_service("service.swap", "fast", Payload::empty())
        .await
        .unwrap_err();
    assert!(matches!(err, KernelError::PluginOverloaded { .. }));

    let v2 = Arc::new(ControlledPlugin::new("test.swap", "service.swap", Some(1)));
    kernel.reload_plugin("test.swap", v2, None).await.unwrap();

    let out: String = kernel
        .call_service("service.swap", "fast", Payload::empty())
        .await
        .unwrap()
        .parse_json()
        .unwrap();
    assert_eq!(out, "ok");

    stuck.abort();
}

struct StackProbePlugin;

impl PluginInstance for StackProbePlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "test.probe".to_owned(),
            version: "0.1.0".to_owned(),
            provides: vec!["service.probe".to_owned()],
            requires: Vec::new(),
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service_with_policy(
                "service.probe",
                CallerPolicy::allow_plugins(["test.caller"]),
            )?;
            Ok(())
        })
    }

    fn invoke_service_with_caller<'a>(
        &'a self,
        caller: &'a Caller,
        _service: &'a str,
        _method: &'a str,
        _input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        let caller = caller.clone();
        Box::pin(async move {
            let caller_active = nacho_kernel::dispatch::is_plugin_in_call_stack("test.caller");
            let self_active = nacho_kernel::dispatch::is_plugin_in_call_stack("test.probe");
            Payload::json(&(caller, caller_active, self_active))
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn isolated_dispatch_propagates_caller_policy_and_active_call_stack() {
    let kernel = Kernel::new();
    kernel
        .register_plugin(Arc::new(StackProbePlugin), Payload::empty())
        .await
        .unwrap();
    kernel
        .register_plugin(Arc::new(CallerPlugin::new("service.probe")), Payload::empty())
        .await
        .unwrap();

    let denied = kernel
        .call_service_with_timeout(
            "service.probe",
            "check",
            Payload::empty(),
            Some(Duration::from_secs(1)),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        denied,
        KernelError::AccessDenied {
            caller: Caller::Host,
            ..
        }
    ));

    let (caller, caller_active, self_active): (Caller, bool, bool) = kernel
        .call_service("service.caller", "check", Payload::empty())
        .await
        .unwrap()
        .parse_json()
        .unwrap();
    assert_eq!(caller, Caller::Plugin("test.caller".to_owned()));
    assert!(caller_active);
    assert!(self_active);
    assert!(!nacho_kernel::dispatch::is_plugin_in_call_stack("test.caller"));
}

#[tokio::test(start_paused = true)]
async fn standard_and_long_running_roots_limit_unbounded_descendants() {
    for class in [CallClass::Standard, CallClass::LongRunning, CallClass::Stream] {
        let root = Duration::from_secs(3);
        let elapsed = chain_timeout(class, root, None).await;
        assert!(elapsed > root - Duration::from_secs(1));
        assert!(elapsed < root - Duration::from_millis(700));
    }
}
