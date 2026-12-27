use super::*;
use crate::default_host_dispatch_policy;
use nacho_contracts::protocol::KernelWorkStatus;
use nacho_kernel::PluginLoader;
use serde_json::Value;
use std::time::Duration;
use tokio::sync::Notify;

const SERVICE: &str = services::LOOP;
const ID: &str = "test.work";

#[derive(Clone, Default)]
struct Gates {
    mounted: Arc<Notify>,
    publish: Arc<Notify>,
    started: Arc<Notify>,
    finish: Arc<Notify>,
}

struct Worker {
    gates: Gates,
    version: &'static str,
}

impl PluginLoader for Gates {
    fn load(&self, bytes: &[u8]) -> Result<Arc<dyn PluginInstance>, KernelError> {
        Ok(Arc::new(Worker {
            gates: self.clone(),
            version: match bytes {
                b"0.1.9" => "0.1.9",
                b"0.1.10" => "0.1.10",
                b"0.1.11" => "0.1.11",
                _ => "2",
            },
        }))
    }
}

impl PluginInstance for Worker {
    fn describe(&self) -> Manifest {
        Manifest {
            id: ID.into(),
            version: self.version.into(),
            provides: vec![SERVICE.into()],
            requires: Vec::new(),
        }
    }

    fn mount<'a>(&'a self, ctx: Context, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service(SERVICE)?;
            if self.version == "2" {
                let write = activation::put("test", "mount", &2)?;
                ctx.call_service(services::STORAGE, "kv_put", Payload::json(&write)?)
                    .await?;
                self.gates.mounted.notify_one();
                self.gates.publish.notified().await;
            }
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
            if method == "run_turn" {
                self.gates.started.notify_one();
                self.gates.finish.notified().await;
            }
            Payload::json(&self.version)
        })
    }
}

async fn setup() -> (Kernel, Gates) {
    let gates = Gates::default();
    let kernel =
        Kernel::with_loader_and_policy(Arc::new(gates.clone()), default_host_dispatch_policy());
    let storage = Arc::new(SqliteStoragePlugin::in_memory().unwrap());
    let control = KernelControlPlugin {
        storage: Some(storage.clone()),
        ..KernelControlPlugin::new(kernel.clone())
    };
    let worker = Worker {
        gates: gates.clone(),
        version: "1",
    };
    let plugins: [Arc<dyn PluginInstance>; 3] = [storage, Arc::new(control), Arc::new(worker)];
    for plugin in plugins {
        kernel
            .register_plugin(plugin, Payload::empty())
            .await
            .unwrap();
    }
    (kernel, gates)
}

async fn install(kernel: &Kernel, automatic: bool) -> Value {
    let mut request = json!({
        "plugins": [{
            "plugin_id": ID, "version": "2", "min_contracts_version": "",
            "sha256": sha256_hex(b"candidate"), "wasm_base64": STANDARD.encode(b"candidate"),
        }],
        "receipt": {"namespace":"test","key":"receipt","value":2},
    });
    if automatic {
        request["defer_if_busy"] = json!(true);
    }
    let input = Payload::json(&request).unwrap();
    let call = kernel.call_service(services::KERNEL_CONTROL, "install_batch", input);
    tokio::time::timeout(Duration::from_secs(3), call)
        .await
        .unwrap()
        .unwrap()
        .parse_json()
        .unwrap()
}

async fn check_status(kernel: &Kernel, count: usize) {
    let status: KernelWorkStatus = kernel
        .call_service(services::KERNEL_CONTROL, "status", Payload::empty())
        .await
        .unwrap()
        .parse_json()
        .unwrap();
    assert_eq!(status.active_work_count, count);
    assert_eq!(status.is_idle, count == 0);
}

async fn check_generation(kernel: &Kernel, version: &str) {
    let actual: String = kernel
        .call_service(SERVICE, "version", Payload::empty())
        .await
        .unwrap()
        .parse_json()
        .unwrap();
    assert_eq!(actual, version);
    for (namespace, key) in [
        ("test", "receipt"),
        ("test", "mount"),
        (WASM_NAMESPACE, ID),
        (WASM_META_NAMESPACE, ID),
    ] {
        let input = Payload::json(&json!({"namespace":namespace, "key":key})).unwrap();
        let res: KvGetRes = kernel
            .call_service(services::STORAGE, "kv_get", input)
            .await
            .unwrap()
            .parse_json()
            .unwrap();
        assert_eq!(res.value.is_some(), version == "2", "{namespace}/{key}");
    }
    let persisted: PersistedPluginsRes = kernel
        .call_service(services::KERNEL_CONTROL, "list_persisted", Payload::empty())
        .await
        .unwrap()
        .parse_json()
        .unwrap();
    assert_eq!(persisted.plugins.len(), usize::from(version == "2"));
}

#[tokio::test]
async fn turn_starting_during_mount_defers_without_publishing_or_saving_receipts() {
    let (kernel, gates) = setup().await;
    let before = kernel.status();
    let batch = install(&kernel, true);
    tokio::pin!(batch);
    tokio::select! {
        _ = gates.mounted.notified() => (),
        result = &mut batch => panic!("unexpected result {result}"),
    }
    let turn = kernel.call_service(SERVICE, "run_turn", Payload::empty());
    tokio::pin!(turn);
    tokio::select! {
        _ = gates.started.notified() => (),
        result = &mut turn => panic!("unexpected result {result:?}"),
    }
    gates.publish.notify_one();
    assert_eq!(batch.await, json!({"deferred":true}));
    check_status(&kernel, 1).await;
    assert_eq!(install(&kernel, true).await, json!({"deferred":true}));
    check_generation(&kernel, "1").await;
    gates.finish.notify_one();
    turn.await.unwrap();
    check_status(&kernel, 0).await;
    assert_eq!(kernel.status(), before);
    check_generation(&kernel, "1").await;
    gates.publish.notify_one();
    assert_eq!(install(&kernel, true).await, json!({"committed":true}));
    check_generation(&kernel, "2").await;
}

#[tokio::test]
async fn batch_checks_manifest_against_bundled_version() {
    for (version, allowed) in [("0.1.9", false), ("0.1.10", true), ("0.1.11", true)] {
        let gates = Gates::default();
        let kernel =
            Kernel::with_loader_and_policy(Arc::new(gates.clone()), default_host_dispatch_policy());
        let worker = Worker {
            gates,
            version: "0.1.10",
        };
        kernel
            .register_plugin(Arc::new(worker), Payload::empty())
            .await
            .unwrap();
        let control = KernelControlPlugin {
            storage: Some(Arc::new(SqliteStoragePlugin::in_memory().unwrap())),
            ..KernelControlPlugin::new(kernel.clone())
        };
        kernel
            .register_plugin(Arc::new(control), Payload::empty())
            .await
            .unwrap();
        let input = Payload::json(&json!({"plugins":[{
            "plugin_id":ID,"version":version,"min_contracts_version":"",
            "sha256":sha256_hex(version.as_bytes()),"wasm_base64":STANDARD.encode(version)
        }]}))
        .unwrap();
        let result = kernel
            .call_service(services::KERNEL_CONTROL, "install_batch", input)
            .await;
        if allowed {
            assert_eq!(
                result.unwrap().parse_json::<Value>().unwrap()["committed"],
                true
            );
        } else {
            assert!(
                matches!(result, Err(KernelError::Plugin {code,..}) if code=="superseded_by_bundled")
            );
        }
    }
}
