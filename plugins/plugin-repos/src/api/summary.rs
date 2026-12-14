use nacho_contracts::services;
use nacho_contracts::storage::{KvDeleteReq, KvGetReq, KvGetRes, KvPutReq};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void};

const NAMESPACE: &str = "plugin_repos";
const SUMMARY_KEY: &str = "summary";

pub(super) async fn load<H: Host>(host: &H) -> Result<Value, HostError> {
    if let Some(count) = read_cached(host).await {
        return Ok(json!({ "updates_available": count }));
    }
    let state = super::build_state(host).await?;
    Ok(json!({ "updates_available": state.updates_available as u64 }))
}

pub(super) async fn save<H: Host>(host: &H, updates_available: usize) {
    let req = KvPutReq {
        namespace: NAMESPACE.to_owned(),
        key: SUMMARY_KEY.to_owned(),
        value: json!({ "updates_available": updates_available as u64 }),
    };
    let _ = call_void(host, services::STORAGE, "kv_put", &req).await;
}

pub(super) async fn invalidate<H: Host>(host: &H) {
    let req = KvDeleteReq {
        namespace: NAMESPACE.to_owned(),
        key: SUMMARY_KEY.to_owned(),
    };
    let _ = call_void(host, services::STORAGE, "kv_delete", &req).await;
}

async fn read_cached<H: Host>(host: &H) -> Option<u64> {
    let req = KvGetReq {
        namespace: NAMESPACE.to_owned(),
        key: SUMMARY_KEY.to_owned(),
    };
    let res: KvGetRes = call_json(host, services::STORAGE, "kv_get", &req)
        .await
        .ok()?;
    res.value?["updates_available"].as_u64()
}

#[cfg(all(test, feature = "native"))]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    use nacho_contracts::services;
    use serde_json::{Value, json};

    use crate::api;
    use crate::host::{Host, HostError, HostFuture, Progress};
    use crate::manifest::SERVICE;

    #[derive(Default)]
    struct SummaryHost {
        store: Mutex<BTreeMap<(String, String), Value>>,
        calls: Mutex<Vec<String>>,
        live: Progress,
    }

    impl Host for SummaryHost {
        fn live(&self) -> &Progress {
            &self.live
        }

        fn call<'a>(
            &'a self,
            service: &'a str,
            method: &'a str,
            input: Value,
        ) -> HostFuture<'a, Result<Value, HostError>> {
            self.calls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(format!("{service}.{method}"));
            let out = match (service, method) {
                (services::STORAGE, "kv_get") => {
                    let ns = input["namespace"].as_str().unwrap_or_default().to_owned();
                    let key = input["key"].as_str().unwrap_or_default().to_owned();
                    let val = self
                        .store
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(&(ns, key))
                        .cloned();
                    Ok(json!({ "value": val }))
                }
                (services::STORAGE, "kv_put") => {
                    let ns = input["namespace"].as_str().unwrap_or_default().to_owned();
                    let key = input["key"].as_str().unwrap_or_default().to_owned();
                    self.store
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert((ns, key), input["value"].clone());
                    Ok(Value::Null)
                }
                (services::STORAGE, "kv_delete") => {
                    let ns = input["namespace"].as_str().unwrap_or_default().to_owned();
                    let key = input["key"].as_str().unwrap_or_default().to_owned();
                    self.store
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&(ns, key));
                    Ok(Value::Null)
                }
                (services::KERNEL_CONTROL, "status") => Ok(json!({
                    "contracts_version": "0.1.0",
                    "plugins": []
                })),
                (services::KERNEL_CONTROL, "list_persisted") => Ok(json!({
                    "contracts_version": "0.1.0",
                    "plugins": []
                })),
                _ => Err(HostError::new("unknown", format!("{service}.{method}"))),
            };
            Box::pin(async move { out })
        }

        fn emit<'a>(
            &'a self,
            _topic: &'a str,
            _data: Value,
        ) -> HostFuture<'a, Result<(), HostError>> {
            Box::pin(async { Ok(()) })
        }
    }

    fn run<F: std::future::Future>(future: F) -> Option<F::Output> {
        let mut pinned = std::pin::pin!(future);
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        match pinned.as_mut().poll(&mut cx) {
            std::task::Poll::Ready(val) => Some(val),
            std::task::Poll::Pending => None,
        }
    }

    #[test]
    fn summary_reads_cached_kv_without_kernel_control_and_falls_back_when_absent() {
        let host = SummaryHost::default();
        let cold = run(api::dispatch(&host, SERVICE, "summary", Value::Null))
            .unwrap()
            .unwrap();
        assert_eq!(cold, json!({ "updates_available": 0 }));
        assert!(
            host.calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c == "service.kernel_control.status")
        );

        host.calls.lock().unwrap().clear();
        host.store.lock().unwrap().insert(
            ("plugin_repos".to_owned(), "summary".to_owned()),
            json!({ "updates_available": 3 }),
        );
        let warm = run(api::dispatch(&host, SERVICE, "summary", Value::Null))
            .unwrap()
            .unwrap();
        assert_eq!(warm, json!({ "updates_available": 3 }));
        assert_eq!(
            *host.calls.lock().unwrap(),
            vec!["service.storage.kv_get".to_owned()]
        );

        run(super::invalidate(&host)).unwrap();
        host.calls.lock().unwrap().clear();
        let rebuilt = run(api::dispatch(&host, SERVICE, "summary", Value::Null))
            .unwrap()
            .unwrap();
        assert_eq!(rebuilt, json!({ "updates_available": 0 }));
        assert!(
            host.calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c == "service.kernel_control.status")
        );
    }
}
