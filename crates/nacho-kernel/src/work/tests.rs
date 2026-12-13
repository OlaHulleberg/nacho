use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Notify;

use crate::{
    BoxFuture, Context, DispatchPolicy, Kernel, KernelError, Manifest, Payload, PluginInstance,
};

const SERVICE: &str = "service.work";

#[derive(Default)]
struct Worker {
    entered: Notify,
    release: Notify,
}

impl PluginInstance for Worker {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "test.worker".into(),
            version: "1".into(),
            provides: vec![SERVICE.into()],
            requires: Vec::new(),
        }
    }

    fn mount<'a>(&'a self, ctx: Context, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service(SERVICE)?;
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        _: &'a str,
        method: &'a str,
        _: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            self.entered.notify_one();
            self.release.notified().await;
            match method {
                "fail" => Err(KernelError::plugin("failed", "work failed")),
                "panic" => panic!("work panicked"),
                _ => Ok(Payload::empty()),
            }
        })
    }
}

async fn setup() -> (Kernel, Arc<Worker>) {
    let policy = DispatchPolicy::default()
        .with_blocking_method("wait")
        .with_blocking_service_method(SERVICE, "fail")
        .with_blocking_service_method(SERVICE, "panic");
    let kernel = Kernel::with_policy(policy);
    let worker = Arc::new(Worker::default());
    kernel
        .register_plugin(worker.clone(), Payload::empty())
        .await
        .unwrap();
    (kernel, worker)
}

fn assert_active(kernel: &Kernel, count: usize) {
    assert_eq!(kernel.active_work_count(), count);
    assert_eq!(kernel.is_idle(), count == 0);
    assert_eq!(kernel.try_hot_swap().is_some(), count == 0);
}

#[tokio::test]
async fn completion_error_and_panic_release_the_guard() {
    let (kernel, worker) = setup().await;
    for method in ["wait", "fail", "panic"] {
        let call = kernel.call_service(SERVICE, method, Payload::empty());
        tokio::pin!(call);
        tokio::select! {
            _ = worker.entered.notified() => assert_active(&kernel, 1),
            result = &mut call => panic!("early result: {result:?}"),
        }
        worker.release.notify_one();
        let result = call.await;
        match method {
            "wait" => assert!(result.is_ok()),
            "fail" => {
                assert!(matches!(result, Err(KernelError::Plugin {code, ..}) if code == "failed"))
            }
            _ => assert!(
                matches!(result, Err(KernelError::Plugin {code, ..}) if code == "call_aborted")
            ),
        }
        assert_active(&kernel, 0);
    }
}

#[tokio::test(start_paused = true)]
async fn timeout_and_dropped_future_cancel_independent_guards() {
    let (kernel, worker) = setup().await;
    let mut first = Box::pin(kernel.call_service(SERVICE, "wait", Payload::empty()));
    tokio::select! {
        _ = worker.entered.notified() => assert_active(&kernel, 1),
        result = &mut first => panic!("early result: {result:?}"),
    }
    let second = kernel.call_service_with_timeout(
        SERVICE,
        "wait",
        Payload::empty(),
        Some(Duration::from_secs(1)),
    );
    tokio::pin!(second);
    tokio::select! {
        _ = worker.entered.notified() => assert_active(&kernel, 2),
        result = &mut second => panic!("early result: {result:?}"),
    }
    assert!(matches!(second.await, Err(KernelError::CallTimeout { .. })));
    tokio::task::yield_now().await;
    assert_active(&kernel, 1);
    drop(first);
    tokio::task::yield_now().await;
    assert_active(&kernel, 0);
}

#[tokio::test(start_paused = true)]
async fn exclusive_publication_delays_work_before_route_lookup() {
    let (kernel, worker) = setup().await;
    let exclusive = kernel.try_hot_swap().unwrap();
    let turn = kernel.call_service(SERVICE, "wait", Payload::empty());
    tokio::pin!(turn);
    assert!(
        tokio::time::timeout(Duration::from_secs(1), &mut turn)
            .await
            .is_err()
    );
    assert_eq!(kernel.active_work_count(), 0);
    worker.release.notify_one();
    kernel
        .call_service(SERVICE, "inspect", Payload::empty())
        .await
        .unwrap();
    kernel.unload("test.worker").await.unwrap();
    drop(exclusive);
    assert!(matches!(turn.await, Err(KernelError::ServiceNotFound(_))));
    assert_active(&kernel, 0);
}
