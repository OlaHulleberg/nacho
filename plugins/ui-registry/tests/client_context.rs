#![cfg(all(feature = "native", not(target_arch = "wasm32")))]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nacho_contracts::protocol::ParallelCall;
use nacho_contracts::services;
use nacho_contracts::storage::{KvEntry, KvListReq, KvListRes, KvPutReq};
use nacho_contracts::ui::{UiClientContext, UiFormFactor, UiInput, UiViewport};
use nacho_kernel::{BoxFuture, Context, Kernel, KernelError, Manifest, Payload, PluginInstance};
use nacho_ui_registry::UiRegistryNativePlugin;
use nacho_ui_shell::ShellNativePlugin;
use serde_json::{Value, json};
use tokio::sync::Notify;

const SHELL: &str = "service.ui.shell";
const PROBE: &str = "test.ui.probe";

#[derive(Default)]
struct Fixture {
    store: Mutex<BTreeMap<(String, String), Value>>,
    parallel: bool,
    fail: AtomicBool,
    pause_next: AtomicBool,
    started: Notify,
    release: Notify,
}

impl Fixture {
    fn list(&self, req: KvListReq) -> Result<Payload, KernelError> {
        let store = self.store.lock().unwrap();
        let entries = store
            .iter()
            .filter(|((ns, _), _)| *ns == req.namespace)
            .map(|((_, key), value)| KvEntry {
                key: key.clone(),
                value: value.clone(),
            })
            .collect();
        Payload::json(&KvListRes { entries })
    }

    async fn render(&self, input: Value) -> Result<Payload, KernelError> {
        if self.pause_next.swap(false, Ordering::SeqCst) {
            self.started.notify_one();
            self.release.notified().await;
        }
        if self.fail.load(Ordering::SeqCst) {
            return Err(KernelError::plugin("failed", "probe unavailable"));
        }
        Payload::json(&json!({
            "id": PROBE, "service": PROBE, "plugin_id": PROBE,
            "root": {"type": "text", "value": input.to_string()}
        }))
    }

    async fn batch(&self, input: Payload) -> Result<Payload, KernelError> {
        let calls: Vec<ParallelCall> = input.parse_json()?;
        let mut results = Vec::new();
        for call in calls {
            let input = Payload::json(&call.input)?;
            let output = self
                .invoke_service(&call.service, &call.method, input)
                .await;
            results.push(
                output
                    .and_then(|p| p.parse_json::<Value>())
                    .map_err(|e| e.to_string()),
            );
        }
        Payload::json(&results)
    }
}

impl PluginInstance for Fixture {
    fn describe(&self) -> Manifest {
        let mut provides = vec![services::STORAGE.to_owned(), PROBE.to_owned()];
        if self.parallel {
            provides.push(services::KERNEL_CONTROL.to_owned());
        }
        Manifest {
            id: PROBE.into(),
            version: "1".into(),
            provides,
            requires: vec![],
        }
    }

    fn mount<'a>(&'a self, ctx: Context, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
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
            match (service, method) {
                (services::STORAGE, "kv_put") => {
                    let req: KvPutReq = input.parse_json()?;
                    self.store
                        .lock()
                        .unwrap()
                        .insert((req.namespace, req.key), req.value);
                    Ok(Payload::empty())
                }
                (services::STORAGE, "kv_get") => Payload::json(&json!({"value": null})),
                (services::STORAGE, "kv_list") => self.list(input.parse_json()?),
                (services::KERNEL_CONTROL, "call_parallel") => self.batch(input).await,
                (PROBE, "render_ui") => self.render(input.parse_json()?).await,
                (PROBE, "ui_action") => Payload::json(&json!({
                    "ok": true, "data": input.parse_json::<Value>()?
                })),
                _ => Err(KernelError::plugin("unknown_method", method)),
            }
        })
    }
}

async fn call(kernel: &Kernel, service: &str, method: &str, input: Value) -> Value {
    let input = Payload::json(&input).unwrap();
    let result = kernel.call_service(service, method, input).await.unwrap();
    result.parse_json().unwrap()
}

async fn mount(parallel: bool) -> (Kernel, Arc<Fixture>) {
    let kernel = Kernel::new();
    let fixture = Arc::new(Fixture {
        parallel,
        ..Fixture::default()
    });
    let plugins: [Arc<dyn PluginInstance>; 3] = [
        fixture.clone(),
        Arc::new(UiRegistryNativePlugin::new()),
        Arc::new(ShellNativePlugin::new()),
    ];
    for plugin in plugins {
        kernel
            .register_plugin(plugin, Payload::empty())
            .await
            .unwrap();
    }
    call(
        &kernel,
        SHELL,
        "register_slot_provider",
        json!({
            "id": PROBE, "plugin_id": PROBE, "service": PROBE, "slot": "center_stage"
        }),
    )
    .await;
    kernel.drain_events().await;
    (kernel, fixture)
}

fn android() -> Value {
    json!({"os":"android", "form_factor":"mobile", "input":"touch", "viewport":"compact"})
}

fn desktop() -> Value {
    json!({"os":"linux", "form_factor":"desktop", "input":"pointer", "viewport":"compact"})
}

fn with_client(mut input: Value, client: &Value) -> Value {
    if !client.is_null() {
        input["client_context"] = client.clone();
    }
    input
}

fn assert_render(snapshot: &Value, client: &Value) {
    let text = &snapshot["root"]["children"][0]["children"][0]["value"];
    let input: Value = serde_json::from_str(text.as_str().unwrap()).unwrap();
    assert_eq!(input, with_client(json!({"slot":"center_stage"}), client));
}

#[tokio::test]
async fn nested_render_update_and_action_keep_context_out_of_payload() {
    for parallel in [true, false] {
        let (kernel, _) = mount(parallel).await;
        let query = json!({"include_surfaces":false, "client_context":android()});
        let snapshot = call(&kernel, services::UI, "get_snapshot", query.clone()).await;
        assert_render(&snapshot, &android());
        assert_eq!(
            call(&kernel, services::UI, "get_snapshot", query).await,
            snapshot
        );
        let mut version = snapshot["version"].clone();
        for client in [android(), desktop(), Value::Null, android()] {
            let query = with_client(json!({"since_version":version}), &client);
            let update = call(&kernel, services::UI, "get_update", query).await;
            if client == android() && version == snapshot["version"] {
                assert_eq!(update["kind"], "unchanged");
            } else {
                assert_eq!(update["kind"], "snapshot");
                assert_render(&update["snapshot"], &client);
                assert_ne!(update["snapshot"]["version"], version);
                version = update["snapshot"]["version"].clone();
            }
        }
        for client in [desktop(), android(), Value::Null] {
            let req = with_client(
                json!({
                    "plugin_id":PROBE, "surface_id":PROBE, "service":PROBE, "action_id":"press",
                    "payload":{"client_context":"business data", "index":3}
                }),
                &client,
            );
            let response = call(&kernel, services::UI, "dispatch_action", req.clone()).await;
            assert_eq!(response["data"], req);
        }
    }
}

#[tokio::test]
async fn direct_slot_cannot_reuse_another_clients_nodes_or_last_good_result() {
    let (kernel, fixture) = mount(true).await;
    let snapshot = call(
        &kernel,
        services::UI,
        "get_snapshot",
        json!({"client_context":android()}),
    )
    .await;
    assert_render(&snapshot, &android());
    fixture.fail.store(true, Ordering::SeqCst);
    for client in [desktop(), Value::Null] {
        let req = with_client(json!({"slot":"center_stage"}), &client);
        assert_eq!(
            call(&kernel, SHELL, "render_slot", req).await["nodes"],
            json!([])
        );
    }
    fixture.fail.store(false, Ordering::SeqCst);
    let req = with_client(json!({"slot":"center_stage"}), &desktop());
    let result = call(&kernel, SHELL, "render_slot", req.clone()).await;
    assert_eq!(result["nodes"][0]["value"], req.to_string());
    let narrow = json!({"client_context":desktop(), "dirty_slots":["overlay"]});
    assert_render(&call(&kernel, SHELL, "render_ui", narrow).await, &desktop());
    assert_render(
        &call(&kernel, SHELL, "render_ui", Value::Null).await,
        &Value::Null,
    );
}

#[tokio::test]
async fn completing_an_old_render_cannot_replace_the_new_client_snapshot() {
    let (kernel, fixture) = mount(false).await;
    fixture.pause_next.store(true, Ordering::SeqCst);
    let first = kernel.clone();
    let pending = tokio::spawn(async move {
        call(
            &first,
            services::UI,
            "get_snapshot",
            json!({"client_context":android()}),
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(3), fixture.started.notified())
        .await
        .unwrap();
    let query = json!({"client_context":desktop(), "include_surfaces":false});
    let second = call(&kernel, services::UI, "get_snapshot", query.clone()).await;
    assert_render(&second, &desktop());
    fixture.release.notify_one();
    assert_render(&pending.await.unwrap(), &android());
    let current = call(&kernel, services::UI, "get_snapshot", query).await;
    assert_eq!(current, second);
    let req = json!({"client_context":desktop(), "since_version":second["version"]});
    assert_eq!(
        call(&kernel, services::UI, "get_update", req).await["kind"],
        "unchanged"
    );
}

#[test]
fn absent_and_future_dimensions_are_unknown() {
    let context: UiClientContext = serde_json::from_value(json!({
        "form_factor":"future", "input":"other", "viewport":"new"
    }))
    .unwrap();
    assert_eq!(context.form_factor, UiFormFactor::Unknown);
    assert_eq!(context.input, UiInput::Unknown);
    assert_eq!(context.viewport, UiViewport::Unknown);
    assert_eq!(context, serde_json::from_value(json!({})).unwrap());
}
