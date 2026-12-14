use super::*;
use crate::host::HostFuture;
use std::sync::Mutex;

#[derive(Default)]
struct Recorder(Mutex<Vec<(String, Value)>>);

impl Host for Recorder {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        Box::pin(async move {
            if service == services::STORAGE {
                return Ok(json!({"value":{"old":{"version":"1"}}}));
            }
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((method.into(), input.clone()));
            if service == "service.ui.app_updater" || input["plugin_id"] == "failed" {
                return Err(HostError::new("disabled", "Service unavailable"));
            }
            assert_eq!(service, services::PLUGIN_REPOS);
            Ok(Value::Null)
        })
    }

    fn emit<'a>(&'a self, _: &'a str, _: Value) -> HostFuture<'a, Result<(), HostError>> {
        Box::pin(async { Ok(()) })
    }
}

#[test]
fn reconciles_only_successful_changes_once_and_tolerates_missing_updater() {
    let host = Recorder::default();
    let mut state = Baseline::default();
    for id in ["a", "b", "failed"] {
        state.pending.insert(id.into(), json!({"repo_id":"repo"}));
    }
    state.pending.insert("old".into(), Value::Null);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    runtime.block_on(reconcile(&host, &mut state)).unwrap();
    assert_eq!(state.pending.len(), 1);
    assert!(state.pending.contains_key("failed"));
    let calls = std::mem::take(&mut *host.0.lock().unwrap());
    let methods: Vec<_> = calls.iter().map(|call| call.0.as_str()).collect();
    assert_eq!(
        methods,
        [
            "refresh_repos",
            "install_plugin",
            "install_plugin",
            "install_plugin",
            "revert_plugin",
            "update_components"
        ]
    );
    for (_, req) in &calls[1..4] {
        assert_eq!(req["skip_reconcile"], true);
    }
    assert_eq!(calls[5].1["count"], 3);
    runtime.block_on(reconcile(&host, &mut state)).unwrap();
    assert!(
        host.0
            .lock()
            .unwrap()
            .iter()
            .all(|(method, _)| method != "update_components")
    );
}
