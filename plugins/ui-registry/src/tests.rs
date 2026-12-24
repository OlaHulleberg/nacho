use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, Waker};

use serde_json::{Value, json};

use crate::host::{Host, HostError, HostFuture};

#[derive(Default)]
struct Actions(AtomicUsize);

impl Host for Actions {
    fn call<'a>(
        &'a self,
        _: &'a str,
        method: &'a str,
        _: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        assert_eq!(method, "ui_action");
        Box::pin(async { Ok(json!({"ok":true, "data":{"download":{"bytes_base64":"YWJjZA=="}}})) })
    }

    fn emit<'a>(&'a self, topic: &'a str, _: Value) -> HostFuture<'a, Result<(), HostError>> {
        assert_eq!(topic, nacho_contracts::topics::UI_UPDATED);
        self.0.fetch_add(1, Ordering::Relaxed);
        Box::pin(async { Ok(()) })
    }
}

#[test]
fn download_returns_original_data_without_broadcasting_a_refresh() {
    let host = Actions::default();
    for (action_id, count) in [("download_file", 0), ("update", 1)] {
        let req = json!({
            "surface_id":"test","service":"service.test","plugin_id":"test","action_id":action_id
        });
        let action =
            crate::api::dispatch(&host, nacho_contracts::services::UI, "dispatch_action", req);
        let mut cx = Context::from_waker(Waker::noop());
        let result = std::pin::pin!(action).as_mut().poll(&mut cx);
        assert!(
            matches!(result, Poll::Ready(Ok(response)) if response["data"]["download"]["bytes_base64"] == "YWJjZA==")
        );
        assert_eq!(host.0.load(Ordering::Relaxed), count);
    }
}
