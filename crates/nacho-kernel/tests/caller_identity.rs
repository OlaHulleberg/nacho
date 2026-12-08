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

    fn with_plugin_policy(mut self, policy: CallerPolicy) -> Self {
        self.plugin_policy = policy;
        self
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
async fn default_policy_allows_all_and_propagates_non_forgeable_caller() {
    let kernel = Kernel::new();
    let target = Arc::new(IdentityServicePlugin::new("plugin.target", "service.target"));
    let relay = Arc::new(RelayPlugin::new("plugin.relay", "service.relay"));

    kernel
        .register_plugin(Arc::clone(&target) as Arc<dyn PluginInstance>, Payload::empty())
        .await
        .unwrap();
    kernel
        .register_plugin(relay, Payload::empty())
        .await
        .unwrap();

    let host_seen: Caller = kernel
        .call_service(
            "service.target",
            "ping",
            Payload::json(&json!({ "caller": "plugin:spoofed" })).unwrap(),
        )
        .await
        .unwrap()
        .parse_json()
        .unwrap();
    assert_eq!(host_seen, Caller::Host);

    let relayed_seen: Caller = forward_from(
        &kernel,
        "service.relay",
        "service.target",
        "ping",
        json!({ "caller": "host" }),
    )
    .await
    .unwrap()
    .parse_json()
    .unwrap();
    assert_eq!(relayed_seen, Caller::Plugin("plugin.relay".into()));
    assert_eq!(target.invocations.load(Ordering::SeqCst), 2);
}

async fn register_relay(kernel: &Kernel, id: &str, service: &str) {
    kernel
        .register_plugin(Arc::new(RelayPlugin::new(id, service)), Payload::empty())
        .await
        .unwrap();
}

#[tokio::test]
async fn service_policy_allow_plugins_enforces_allowlist_before_dispatch() {
    let kernel = Kernel::new();
    let target = Arc::new(
        IdentityServicePlugin::new("plugin.secret", "service.secret")
            .with_service_policy(CallerPolicy::allow_plugins(["plugin.allowed"])),
    );
    let invocations = Arc::clone(&target.invocations);

    kernel.register_plugin(target, Payload::empty()).await.unwrap();
    register_relay(&kernel, "plugin.allowed", "service.allowed").await;
    register_relay(&kernel, "plugin.denied", "service.denied").await;

    let host_err = kernel
        .call_service("service.secret", "read", Payload::empty())
        .await
        .unwrap_err();
    assert_eq!(
        host_err,
        KernelError::AccessDenied {
            service: "service.secret".into(),
            caller: Caller::Host,
        }
    );

    let denied_err = forward_from(&kernel, "service.denied", "service.secret", "read", json!(null))
        .await
        .unwrap_err();
    assert_eq!(
        denied_err,
        KernelError::AccessDenied {
            service: "service.secret".into(),
            caller: Caller::Plugin("plugin.denied".into()),
        }
    );
    assert_eq!(invocations.load(Ordering::SeqCst), 0);

    let allowed_caller: Caller =
        forward_from(&kernel, "service.allowed", "service.secret", "read", json!(null))
            .await
            .unwrap()
            .parse_json()
            .unwrap();
    assert_eq!(allowed_caller, Caller::Plugin("plugin.allowed".into()));
    assert_eq!(invocations.load(Ordering::SeqCst), 1);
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

#[tokio::test]
async fn plugin_level_caller_policy_and_hotswap_updates() {
    let kernel = Kernel::new();
    let initial = Arc::new(
        IdentityServicePlugin::new("plugin.scoped", "service.scoped")
            .with_plugin_policy(CallerPolicy::allow_host_and_plugins(["plugin.alpha"])),
    );
    kernel.register_plugin(initial, Payload::empty()).await.unwrap();
    register_relay(&kernel, "plugin.alpha", "service.alpha").await;
    register_relay(&kernel, "plugin.beta", "service.beta").await;

    assert!(kernel.call_service("service.scoped", "get", Payload::empty()).await.is_ok());
    assert!(forward_from(&kernel, "service.alpha", "service.scoped", "get", json!(null)).await.is_ok());
    assert!(matches!(
        forward_from(&kernel, "service.beta", "service.scoped", "get", json!(null)).await,
        Err(KernelError::AccessDenied { .. })
    ));

    let reloaded = Arc::new(
        IdentityServicePlugin::new("plugin.scoped", "service.scoped")
            .with_plugin_policy(CallerPolicy::allow_plugins(["plugin.beta"])),
    );
    kernel.reload_plugin("plugin.scoped", reloaded, None).await.unwrap();

    assert!(matches!(
        forward_from(&kernel, "service.alpha", "service.scoped", "get", json!(null)).await,
        Err(KernelError::AccessDenied { .. })
    ));
    assert!(forward_from(&kernel, "service.beta", "service.scoped", "get", json!(null)).await.is_ok());
}

#[tokio::test]
async fn service_policy_override_beats_plugin_default_policy() {
    let kernel = Kernel::new();
    let plugin = Arc::new(
        IdentityServicePlugin::new("plugin.mixed", "service.public")
            .with_plugin_policy(CallerPolicy::host_only())
            .with_service_policy(CallerPolicy::allow_all()),
    );
    kernel
        .register_plugin(plugin, Payload::empty())
        .await
        .unwrap();
    kernel
        .register_plugin(
            Arc::new(RelayPlugin::new("plugin.any", "service.any")),
            Payload::empty(),
        )
        .await
        .unwrap();

    let seen: Caller = forward_from(&kernel, "service.any", "service.public", "get", json!(null))
        .await
        .unwrap()
        .parse_json()
        .unwrap();
    assert_eq!(seen, Caller::Plugin("plugin.any".into()));
}
