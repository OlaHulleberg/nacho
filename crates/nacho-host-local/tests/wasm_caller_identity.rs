#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::error::Error;
use std::sync::{Arc, Mutex};

use nacho_contracts::services;
use nacho_contracts::storage::{KvGetReq, KvGetRes, KvPutReq, NamespaceScopeReq};
use nacho_host_local::WasmtimeLoader;
use nacho_host_local::capabilities::SqliteStoragePlugin;
use nacho_kernel::{
    BoxFuture, Caller, CallerPolicy, Context, Kernel, KernelError, Manifest, Payload,
    PluginInstance,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Debug, Deserialize)]
struct WhoamiRes {
    caller: Option<Caller>,
    mount_caller: Option<Caller>,
}

#[derive(Debug, Serialize, Deserialize)]
struct ForwardReq {
    service: String,
    method: String,
    input: serde_json::Value,
}

struct NativePeer {
    id: String,
    service: String,
    policy: CallerPolicy,
    ctx_cell: Mutex<Option<Context>>,
}

impl NativePeer {
    fn new(id: &str, service: &str, policy: CallerPolicy) -> Self {
        Self {
            id: id.to_owned(),
            service: service.to_owned(),
            policy,
            ctx_cell: Mutex::new(None),
        }
    }
}

impl PluginInstance for NativePeer {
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
            ctx.provide_service_with_policy(self.service.clone(), self.policy.clone())?;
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
            ctx.call_service(&req.service, &req.method, Payload::json(&req.input)?)
                .await
        })
    }
}

async fn forward_via(
    kernel: &Kernel,
    relay_service: &str,
    service: &str,
    method: &str,
    input: serde_json::Value,
) -> Result<Payload, KernelError> {
    let req = ForwardReq {
        service: service.to_owned(),
        method: method.to_owned(),
        input,
    };
    kernel
        .call_service(relay_service, "forward", Payload::json(&req)?)
        .await
}

async fn setup_kernel() -> Result<Kernel, Box<dyn Error>> {
    let wasm = common::build_wasm_plugin(
        "crates/nacho-host-local/tests/fixtures/caller-identity",
        "nacho_test_caller_identity",
        "caller-identity",
    )?;
    let loader = Arc::new(WasmtimeLoader::new(tokio::runtime::Handle::current())?);
    let kernel = Kernel::with_loader(loader);
    kernel
        .register_plugin(Arc::new(SqliteStoragePlugin::in_memory()?), Payload::empty())
        .await?;
    kernel.load_bytes(&wasm, Payload::empty()).await?;
    kernel
        .register_plugin(
            Arc::new(NativePeer::new(
                "test.allowed-native",
                "native.allowed",
                CallerPolicy::allow_host_and_plugins(["test.wasm-caller"]),
            )),
            Payload::empty(),
        )
        .await?;
    kernel
        .register_plugin(
            Arc::new(NativePeer::new(
                "test.denied-native",
                "native.denied",
                CallerPolicy::allow_host_and_plugins(["test.other-plugin"]),
            )),
            Payload::empty(),
        )
        .await?;
    kernel
        .register_plugin(
            Arc::new(NativePeer::new("host", "native.fake_host", CallerPolicy::AllowAll)),
            Payload::empty(),
        )
        .await?;
    Ok(kernel)
}

async fn assert_inbound_whoami(kernel: &Kernel) -> Result<(), Box<dyn Error>> {
    let host_whoami: WhoamiRes = kernel
        .call_service(
            "fixture.open",
            "whoami",
            Payload::json(&json!({ "caller": "plugin:forged" }))?,
        )
        .await?
        .parse_json()?;
    assert_eq!(host_whoami.caller, Some(Caller::Host));
    assert_eq!(host_whoami.mount_caller, None);

    let native_whoami: WhoamiRes = forward_via(
        kernel,
        "native.allowed",
        "fixture.open",
        "whoami",
        json!({ "caller": "host" }),
    )
    .await?
    .parse_json()?;
    assert_eq!(
        native_whoami.caller,
        Some(Caller::Plugin("test.allowed-native".into()))
    );
    Ok(())
}

async fn assert_inbound_scoped_services(kernel: &Kernel) -> Result<(), Box<dyn Error>> {
    let scoped_ok: WhoamiRes =
        forward_via(kernel, "native.allowed", "fixture.scoped", "whoami", json!(null))
            .await?
            .parse_json()?;
    assert_eq!(
        scoped_ok.caller,
        Some(Caller::Plugin("test.allowed-native".into()))
    );
    assert_eq!(
        forward_via(kernel, "native.denied", "fixture.scoped", "whoami", json!(null)).await,
        Err(KernelError::AccessDenied {
            service: "fixture.scoped".into(),
            caller: Caller::Plugin("test.denied-native".into()),
        })
    );
    assert_eq!(
        kernel
            .call_service("fixture.scoped", "whoami", Payload::empty())
            .await,
        Err(KernelError::AccessDenied {
            service: "fixture.scoped".into(),
            caller: Caller::Host,
        })
    );
    let host_only_ok: WhoamiRes = kernel
        .call_service("fixture.host_only", "whoami", Payload::empty())
        .await?
        .parse_json()?;
    assert_eq!(host_only_ok.caller, Some(Caller::Host));
    assert_eq!(
        forward_via(kernel, "native.fake_host", "fixture.host_only", "whoami", json!(null)).await,
        Err(KernelError::AccessDenied {
            service: "fixture.host_only".into(),
            caller: Caller::Plugin("host".into()),
        })
    );
    Ok(())
}

async fn assert_outbound_and_storage(kernel: &Kernel) -> Result<(), Box<dyn Error>> {
    let wasm_to_allowed: Caller =
        forward_via(kernel, "fixture.open", "native.allowed", "whoami", json!(null))
            .await?
            .parse_json()?;
    assert_eq!(wasm_to_allowed, Caller::Plugin("test.wasm-caller".into()));
    let wasm_to_denied =
        forward_via(kernel, "fixture.open", "native.denied", "whoami", json!(null)).await;
    assert!(matches!(
        wasm_to_denied,
        Err(KernelError::Plugin { ref code, .. }) if code == "access_denied"
    ));

    let put_open = serde_json::to_value(KvPutReq {
        namespace: "open_ns".into(),
        key: "k".into(),
        value: json!("v"),
    })?;
    let get_open = serde_json::to_value(KvGetReq {
        namespace: "open_ns".into(),
        key: "k".into(),
    })?;
    forward_via(kernel, "native.allowed", services::STORAGE, "kv_put", put_open).await?;
    let read_open: KvGetRes =
        forward_via(kernel, "fixture.open", services::STORAGE, "kv_get", get_open)
            .await?
            .parse_json()?;
    assert_eq!(read_open.value, Some(json!("v")));

    let scope = serde_json::to_value(NamespaceScopeReq {
        namespace: "private_ns".into(),
        allow_host: false,
        allowed_plugins: vec!["test.allowed-native".into()],
    })?;
    let get_private = serde_json::to_value(KvGetReq {
        namespace: "private_ns".into(),
        key: "secret".into(),
    })?;
    forward_via(kernel, "native.allowed", services::STORAGE, "scope_namespace", scope).await?;
    let read_private =
        forward_via(kernel, "fixture.open", services::STORAGE, "kv_get", get_private).await;
    assert!(matches!(
        read_private,
        Err(KernelError::Plugin { ref code, .. }) if code == "access_denied"
    ));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn wasm_caller_identity_and_opt_in_scoping_end_to_end() -> Result<(), Box<dyn Error>> {
    let kernel = setup_kernel().await?;
    assert_inbound_whoami(&kernel).await?;
    assert_inbound_scoped_services(&kernel).await?;
    assert_outbound_and_storage(&kernel).await?;
    Ok(())
}
