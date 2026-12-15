use super::*;
use crate::host::HostFuture;
use std::sync::Mutex;

#[derive(Default)]
struct Recorder {
    calls: Mutex<Vec<(String, Value)>>,
    batch_supported: bool,
}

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
            self.calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((method.into(), input.clone()));
            if service == "service.ui.app_updater" || input["plugin_id"] == "failed" {
                return Err(HostError::new("disabled", "Service unavailable"));
            }
            if method == "install_plugins" {
                if !self.batch_supported {
                    return Err(HostError::new("unknown_method", "unsupported"));
                }
                let mut installed = Vec::new();
                let mut failed = Vec::new();
                for req in input["plugins"].as_array().into_iter().flatten() {
                    let id = req["plugin_id"].as_str().unwrap_or_default().to_owned();
                    if id == "failed" {
                        failed.push(id);
                    } else {
                        installed.push(id);
                    }
                }
                return Ok(json!({"installed": installed, "failed": failed}));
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
    let calls = std::mem::take(&mut *host.calls.lock().unwrap());
    let methods: Vec<_> = calls.iter().map(|call| call.0.as_str()).collect();
    assert_eq!(
        methods,
        [
            "refresh_repos",
            "install_plugins",
            "install_plugin",
            "install_plugin",
            "install_plugin",
            "revert_plugin",
            "update_components"
        ]
    );
    for (_, req) in &calls[2..5] {
        assert_eq!(req["skip_reconcile"], true);
    }
    assert_eq!(calls[6].1["count"], 3);
    assert_eq!(calls[6].1["background"], true);
    runtime.block_on(reconcile(&host, &mut state)).unwrap();
    assert!(
        host.calls
            .lock()
            .unwrap()
            .iter()
            .all(|(method, _)| method != "update_components")
    );
}

#[test]
fn reconciles_multiple_plugins_via_single_install_plugins_batch() {
    let host = Recorder {
        calls: Mutex::default(),
        batch_supported: true,
    };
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
    let calls = std::mem::take(&mut *host.calls.lock().unwrap());
    let methods: Vec<_> = calls.iter().map(|call| call.0.as_str()).collect();
    assert_eq!(
        methods,
        [
            "refresh_repos",
            "install_plugins",
            "revert_plugin",
            "update_components"
        ]
    );
    assert_eq!(calls[1].1["plugins"].as_array().unwrap().len(), 3);
    assert_eq!(calls[3].1["count"], 3);
    assert_eq!(calls[3].1["background"], true);
}
