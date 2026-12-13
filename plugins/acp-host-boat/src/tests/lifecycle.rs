use super::*;
use crate::manifest::{REQUIRES, UPDATE_SERVICE};
use nacho_kernel::{BoxFuture, Context, Kernel, KernelError, Manifest, Payload, PluginInstance};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Poll, Waker};

#[derive(Default)]
struct Dependencies {
    host: FakeHost,
    posting: AtomicBool,
}

impl PluginInstance for Dependencies {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "test.dependencies".into(),
            version: "1.0.0".into(),
            provides: REQUIRES.map(str::to_owned).to_vec(),
            requires: vec![],
        }
    }

    fn mount<'a>(&'a self, ctx: Context, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            for service in REQUIRES {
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
            let input: Value = input.parse_json()?;
            if service == services::HTTP && input["method"] == "POST" {
                self.posting.store(true, Ordering::SeqCst);
                return std::future::pending().await;
            }
            let value = self
                .host
                .call(service, method, input)
                .await
                .map_err(|error| KernelError::plugin(error.code, error.message))?;
            Payload::json(&value)
        })
    }
}

#[test]
fn reads_finish_during_pending_lifecycle_mutation() -> Result<(), KernelError> {
    let kernel = Kernel::new();
    let deps = Arc::new(Dependencies::default());
    block_on(kernel.register_plugin(deps.clone(), Payload::empty()))?;
    let plugin = Arc::new(crate::AcpHostBoatNativePlugin::new());
    block_on(kernel.register_plugin(plugin, Payload::empty()))?;

    let mut cx = std::task::Context::from_waker(Waker::noop());
    let input = Payload::json(&json!({"session_id":""}))?;
    let mut pending = std::pin::pin!(kernel.call_service(SERVICE, "ensure_endpoint", input));
    assert!(pending.as_mut().poll(&mut cx).is_pending());
    assert!(deps.posting.load(Ordering::SeqCst));
    for (service, method) in [
        (UPDATE_SERVICE, "list"),
        (SERVICE, "peek_endpoint"),
        (SERVICE, "inventory"),
        (SERVICE, "refresh"),
        (SERVICE, "persist_auth"),
    ] {
        let mut read = std::pin::pin!(kernel.call_service(service, method, Payload::empty()));
        let result = read.as_mut().poll(&mut cx);
        assert!(matches!(result, Poll::Ready(Ok(_))), "{method}: {result:?}");
    }
    assert!(pending.as_mut().poll(&mut cx).is_pending());
    Ok(())
}
