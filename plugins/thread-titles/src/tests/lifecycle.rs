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
                services::TIMER,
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
async fn title_request_event_generates_immediately() {
    let (kernel, services) = mount().await;
    let wait = Duration::from_secs(3);
    let request = Payload::json(&json!({"session_id":"s","content":"Prompt"})).unwrap();
    timeout(wait, kernel.emit(topics::THREAD_TITLE_REQUEST, request))
        .await
        .unwrap()
        .unwrap();
    timeout(wait, services.started.notified()).await.unwrap();
    services.release.notify_one();
    timeout(wait, services.committed.notified()).await.unwrap();
    let fixture = services.fixture.lock().unwrap();
    assert_eq!(fixture.session["title"], "Fresh thread name");
    assert_eq!(fixture.calls[0]["messages"][1]["content"], "Prompt");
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
    timeout(wait, kernel.drain_events()).await.unwrap();
    assert!(services.fixture.lock().unwrap().calls.is_empty());
    assert!(services.fixture.lock().unwrap().writes.is_empty());
}

#[tokio::test]
async fn blocked_cold_generation_coalesces_and_reuses_token_until_applied() {
    let (kernel, services) = mount().await;
    let wait = Duration::from_secs(3);
    {
        let mut f = services.fixture.lock().unwrap();
        f.providers["providers"] = json!([preset("a", false, "a-fast", 100)]);
        f.errors.push_back("unavailable");
    }
    let activity = || async {
        let out = kernel
            .call_service(services::THREAD_TITLES, "activity", Payload::empty())
            .await
            .unwrap();
        out.parse_json::<Value>().unwrap()["sessions"]["s"].clone()
    };
    kernel
        .emit(topics::SESSION_EVENT, Payload::json(&event(2)).unwrap())
        .await
        .unwrap();
    timeout(wait, services.started.notified()).await.unwrap();
    let pending = activity().await;
    assert_eq!(pending["phase"], "generating");
    assert_eq!(pending["original_title"], "Original");
    let req = Payload::json(&json!({"session_id":"s"})).unwrap();
    timeout(
        wait,
        kernel.call_service(services::THREAD_TITLES, "regenerate", req),
    )
    .await
    .unwrap()
    .unwrap();
    services.release.notify_one();
    timeout(wait, services.started.notified()).await.unwrap();
    assert_eq!(pending, activity().await);
    assert_eq!(services.fixture.lock().unwrap().delays, [250]);
    services.release.notify_one();
    timeout(wait, services.committed.notified()).await.unwrap();
    let applied = activity().await;
    assert_eq!(applied["token"], pending["token"]);
    assert_eq!(applied["phase"], "applied");
    assert_eq!(applied["candidate_title"], "Fresh thread name");
    kernel.disable(ID).await.unwrap();
    assert_eq!(
        services.fixture.lock().unwrap().activity["sessions"],
        json!({})
    );
}

#[tokio::test]
async fn cancelled_regeneration_clears_pending_activity() {
    let (kernel, services) = mount().await;
    let request = Payload::json(&json!({"session_id":"s"})).unwrap();
    let owner = kernel.clone();
    let task = tokio::spawn(async move {
        owner
            .call_service(services::THREAD_TITLES, "regenerate", request)
            .await
    });
    timeout(Duration::from_secs(3), services.started.notified())
        .await
        .unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    timeout(Duration::from_secs(3), async {
        while services.fixture.lock().unwrap().activity["sessions"] != json!({}) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(services.fixture.lock().unwrap().writes.is_empty());
}

#[tokio::test]
async fn outdated_timer_and_mount_cannot_remove_a_new_operation() {
    use crate::activity;
    let host = Mock::default();
    let epoch = activity::reset(&host, None).await;
    let old = activity::begin(&host, "s", "Original").await.unwrap();
    let state = host.lock().unwrap().activity.clone();
    let timer: activity::Operation = serde_json::from_value(json!({
        "epoch":epoch, "id":"s", "token":state["sessions"]["s"]["token"]
    }))
    .unwrap();
    host.lock().unwrap().activity["sessions"]["s"]["expires_at_ms"] = json!(0);
    assert!(activity::read(&host, None).await.sessions.is_empty());
    timer.expire(&host).await;
    assert_eq!(host.lock().unwrap().activity["sessions"], json!({}));
    activity::reset(&host, None).await;
    let new = activity::begin(&host, "s", "Original").await.unwrap();
    activity::reset(&host, Some(epoch)).await;
    timer.expire(&host).await;
    assert!(old.candidate("Obsolete").await.is_err());
    old.finish(false).await;
    assert_eq!(activity::read(&host, None).await.sessions.len(), 1);
    new.finish(false).await;
    assert!(activity::read(&host, None).await.sessions.is_empty());
}
