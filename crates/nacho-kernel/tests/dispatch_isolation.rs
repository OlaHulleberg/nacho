#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use nacho_kernel::{
    BoxFuture, CallClass, Context, DispatchPolicy, Kernel, KernelError, Manifest, Payload,
    PluginInstance, PluginQueuePolicy,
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
