#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use nacho_kernel::{
    BoxFuture, Caller, CallerPolicy, Context, Kernel, KernelError, Manifest, Payload,
    PluginInstance,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ForwardReq {
    service: String,
    method: String,
    input: serde_json::Value,
}

struct IdentityServicePlugin {
    id: String,
    service: String,
    plugin_policy: CallerPolicy,
    service_policy: Option<CallerPolicy>,
    invocations: Arc<AtomicUsize>,
    last_caller: Arc<Mutex<Option<Caller>>>,
}

impl IdentityServicePlugin {
    fn new(id: &str, service: &str) -> Self {
        Self {
            id: id.to_owned(),
            service: service.to_owned(),
            plugin_policy: CallerPolicy::AllowAll,
            service_policy: None,
            invocations: Arc::new(AtomicUsize::new(0)),
            last_caller: Arc::new(Mutex::new(None)),
        }
    }

    fn with_service_policy(mut self, policy: CallerPolicy) -> Self {
        self.service_policy = Some(policy);
        self
    }
}

impl PluginInstance for IdentityServicePlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: self.id.clone(),
            version: "0.1.0".into(),
            provides: vec![self.service.clone()],
            requires: Vec::new(),
        }
    }

    fn caller_policy(&self) -> CallerPolicy {
        self.plugin_policy.clone()
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            match &self.service_policy {
                Some(policy) => {
                    ctx.provide_service_with_policy(self.service.clone(), policy.clone())?;
                }
                None => {
                    ctx.provide_service(self.service.clone())?;
                }
            }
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
        Box::pin(async move {
            self.invocations.fetch_add(1, Ordering::SeqCst);
            *self.last_caller.lock().unwrap() = Some(caller.clone());
            Payload::json(caller)
        })
    }
}

struct RelayPlugin {
    id: String,
    service: String,
    ctx_cell: Mutex<Option<Context>>,
}

impl RelayPlugin {
    fn new(id: &str, service: &str) -> Self {
        Self {
            id: id.to_owned(),
            service: service.to_owned(),
            ctx_cell: Mutex::new(None),
        }
    }
}

impl PluginInstance for RelayPlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: self.id.clone(),
            version: "0.1.0".into(),
            provides: vec![self.service.clone()],
            requires: Vec::new(),
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service(self.service.clone())?;
            *self.ctx_cell.lock().unwrap() = Some(ctx);
            Ok(())
        })
    }

    fn invoke_service_with_caller<'a>(
        &'a self,
        caller: &'a Caller,
        _service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            if method == "whoami" {
                return Payload::json(caller);
            }
            let req: ForwardReq = input.parse_json()?;
            let ctx = self.ctx_cell.lock().unwrap().clone().unwrap();
            let payload = Payload::json(&req.input)?;
            ctx.call_service(&req.service, &req.method, payload).await
        })
    }
}

async fn forward_from(
    kernel: &Kernel,
    relay_service: &str,
    target_service: &str,
    target_method: &str,
    input: serde_json::Value,
) -> Result<Payload, KernelError> {
    let req = ForwardReq {
        service: target_service.to_owned(),
        method: target_method.to_owned(),
        input,
    };
    kernel
        .call_service(relay_service, "forward", Payload::json(&req).unwrap())
        .await
}

#[tokio::test]
async fn host_only_policy_rejects_plugin_named_host() {
    let kernel = Kernel::new();
    let target = Arc::new(
        IdentityServicePlugin::new("plugin.admin", "service.admin")
            .with_service_policy(CallerPolicy::host_only()),
    );

    kernel
        .register_plugin(target, Payload::empty())
        .await
        .unwrap();
    kernel
        .register_plugin(
            Arc::new(RelayPlugin::new("host", "service.fake_host")),
            Payload::empty(),
        )
        .await
        .unwrap();

    let host_seen: Caller = kernel
        .call_service("service.admin", "op", Payload::empty())
        .await
        .unwrap()
        .parse_json()
        .unwrap();
    assert_eq!(host_seen, Caller::Host);

    let spoof_err = forward_from(&kernel, "service.fake_host", "service.admin", "op", json!(null))
        .await
        .unwrap_err();
    assert_eq!(
        spoof_err,
        KernelError::AccessDenied {
            service: "service.admin".into(),
            caller: Caller::Plugin("host".into()),
        }
    );
}
