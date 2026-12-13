use std::sync::Arc;
use std::time::Duration;

use nacho_contracts::topics;
use nacho_kernel::{BoxFuture, Context, Kernel, KernelError, Manifest, Payload, PluginInstance};
use tokio::sync::Notify;
use tokio::time::timeout;

use super::*;
use crate::ThreadTitlesNativePlugin;

#[derive(Default)]
struct Services {
    fixture: Mock,
    started: Notify,
    release: Notify,
    committed: Notify,
}

impl PluginInstance for Services {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "test.services".into(),
            version: "1".into(),
            requires: vec![],
            provides: [
                services::STORAGE,
                services::SESSION,
                services::PROVIDERS,
                services::LLM,
                SHELL,
            ]
            .map(str::to_owned)
            .to_vec(),
        }
    }

    fn mount<'a>(&'a self, ctx: Context, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            for key in self.describe().provides {
                ctx.provide_service(key)?;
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
            if method == "complete" {
                self.started.notify_one();
                self.release.notified().await;
            }
            let output = self
                .fixture
                .call(service, method, input.parse_json()?)
                .await
                .map_err(|e| KernelError::plugin(e.code, e.message))?;
            if method == "set_title" {
                self.committed.notify_one();
            }
            Payload::json(&output)
        })
    }
}

async fn mount() -> (Kernel, Arc<Services>) {
    let kernel = Kernel::new();
    let services = Arc::new(Services::default());
    kernel
        .register_plugin(services.clone(), Payload::empty())
        .await
        .unwrap();
    kernel
        .register_plugin(Arc::new(ThreadTitlesNativePlugin::new()), Payload::empty())
        .await
        .unwrap();
    (kernel, services)
}

#[tokio::test]
async fn event_returns_before_completion_and_concurrent_manual_title_wins() {
    let (kernel, services) = mount().await;
    let wait = Duration::from_secs(3);
    let delivery = kernel.emit(topics::SESSION_EVENT, Payload::json(&event(2)).unwrap());
    timeout(wait, delivery).await.unwrap().unwrap();
    timeout(wait, services.started.notified()).await.unwrap();
    services.fixture.lock().unwrap().session =
        json!({"id":"s","title":"Edited","title_source":"manual"});
    services.release.notify_one();
    timeout(wait, services.committed.notified()).await.unwrap();
    let fixture = services.fixture.lock().unwrap();
    assert_eq!(fixture.session["title"], "Edited");
    assert_eq!(fixture.writes[0]["expected_title"], "Original");
}

#[tokio::test]
async fn disabling_and_unloading_remove_section_and_service() {
    let (kernel, services) = mount().await;
    let providers = || kernel.providers_for_services(&[services::THREAD_TITLES.into()]);
    let label = || services.fixture.lock().unwrap().section["label"].clone();
    assert_eq!(providers(), [ID]);
    assert_eq!(label(), "Thread Titles");
    kernel.disable(ID).await.unwrap();
    assert!(providers().is_empty());
    assert!(label().is_null());
    kernel.enable(ID).await.unwrap();
    assert_eq!(label(), "Thread Titles");
    kernel.unload(ID).await.unwrap();
    assert!(providers().is_empty());
    assert!(label().is_null());
}

#[tokio::test]
async fn retired_mount_cannot_commit_late_completion() {
    let (kernel, services) = mount().await;
    let wait = Duration::from_secs(3);
    kernel
        .emit(topics::SESSION_EVENT, Payload::json(&event(2)).unwrap())
        .await
        .unwrap();
    timeout(wait, services.started.notified()).await.unwrap();
    kernel.disable(ID).await.unwrap();
    kernel.enable(ID).await.unwrap();
    services.release.notify_one();
    timeout(wait, async {
        while services.fixture.lock().unwrap().calls.is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(services.fixture.lock().unwrap().writes.is_empty());
}
