use super::*;
use nacho_contracts::ui::{
    UiActionReq, UiClientContext, UiFormFactor, UiInput, UiUpdateRes, UiViewport,
};
use serde_json::json;

pub(super) fn context() -> UiClientContext {
    UiClientContext {
        os: "android".into(),
        form_factor: UiFormFactor::Mobile,
        input: UiInput::Touch,
        viewport: UiViewport::Compact,
    }
}

fn send<T: Send>(future: T) -> T {
    future
}

#[tokio::test]
async fn authenticated_ui_only_preserves_actions_and_versions() {
    let worker = Worker::new().await;
    let action = UiActionReq {
        surface_id: "surface".into(),
        plugin_id: "example".into(),
        service: "service.example".into(),
        action_id: "example_action".into(),
        payload: json!({"images":[{"data_base64":"bmFjaG8="}], "fields":{"prompt":"Hello"}}),
    };
    let serve = async {
        worker
            .request("GET /ui/device")
            .await
            .json(json!({"version":9, "root":{"type":"spacer"}}))
            .await;
        let posted = worker.request("POST /ui/device/action").await;
        assert_eq!(posted.body, json!(action));
        posted.json(json!({"ok":true, "data":{"example":87}})).await;
        worker
            .request("GET /ui/device/update?since=9")
            .await
            .json(json!({"kind":"patch","patch":{"base_version":9,"version":10,"ops":[]}}))
            .await;
        worker
            .request("GET /ui/device/update")
            .await
            .json(json!({"kind":"unchanged","version":10}))
            .await;
    };
    let exercise = async {
        let version = send(worker.client.get_ui_snapshot(&context()))
            .await
            .unwrap()
            .version;
        let response = send(worker.client.dispatch_ui_action(&action, &context()))
            .await
            .unwrap();
        assert_eq!(response.data["example"], 87);
        let update = send(worker.client.get_ui_update(Some(version), &context()))
            .await
            .unwrap();
        assert!(matches!(update, UiUpdateRes::Patch { patch } if patch.version == 10));
        let update = worker.client.get_ui_update(None, &context()).await.unwrap();
        assert_eq!(update, UiUpdateRes::Unchanged { version: 10 });
    };
    tokio::join!(serve, exercise);
}

#[tokio::test]
async fn no_fallback_on_wrong_scope_empty_or_rejected_response() {
    let worker = Worker::new().await;
    let serve = async {
        for status in [
            "200 OK",
            "302 Found",
            "403 Forbidden",
            "404 Not Found",
            "500 Error",
        ] {
            worker
                .request("GET /ui/device")
                .await
                .respond(
                    status,
                    "application/json",
                    r#"{"error":"private 401 Unauthorized"}"#,
                )
                .await;
        }
    };
    let exercise = async {
        for transient in [false, false, false, false, true] {
            let error = worker.client.get_ui_snapshot(&context()).await.unwrap_err();
            assert!(!matches!(error, crate::Error::DeviceUnauthorized));
            assert_eq!(error.is_transient(), transient);
            assert!(!error.to_string().contains("private"));
        }
    };
    tokio::join!(serve, exercise);
}

#[tokio::test]
async fn outstanding_action_does_not_block_ui_updates() {
    let worker = Worker::new().await;
    let (started, wait) = tokio::sync::oneshot::channel();
    let serve = async {
        let action = worker.request("POST /ui/device/action").await;
        started.send(()).unwrap();
        worker
            .request("GET /ui/device/update?since=12")
            .await
            .json(json!({"kind":"unchanged","version":12}))
            .await;
        action.json(json!({"ok":false, "message":"Stopped"})).await;
    };
    let action = UiActionReq {
        surface_id: "surface".into(),
        plugin_id: "example".into(),
        service: "service.example".into(),
        action_id: "example_action".into(),
        payload: Value::Null,
    };
    let update = async {
        wait.await.unwrap();
        worker
            .client
            .get_ui_update(Some(12), &context())
            .await
            .unwrap()
    };
    let client = context();
    let ((), response, update) = tokio::join!(
        serve,
        worker.client.dispatch_ui_action(&action, &client),
        update
    );
    assert_eq!(update, UiUpdateRes::Unchanged { version: 12 });
    assert_eq!(response.unwrap().message.as_deref(), Some("Stopped"));
}

#[tokio::test]
async fn unauthorized_device_requests_report_session_loss() {
    let worker = Worker::new().await;
    let serve = async {
        for method in [
            "GET /ui/device",
            "GET /ui/device/update",
            "POST /ui/device/action",
        ] {
            worker
                .request(method)
                .await
                .respond("401 Unauthorized", "text/plain", "private")
                .await;
        }
    };
    let exercise = async {
        let action = UiActionReq {
            surface_id: "surface".into(),
            plugin_id: "example".into(),
            service: "service.example".into(),
            action_id: "example_action".into(),
            payload: json!({}),
        };
        let client = &worker.client;
        let context = context();
        for error in [
            client.get_ui_snapshot(&context).await.unwrap_err(),
            client.get_ui_update(None, &context).await.unwrap_err(),
            client
                .dispatch_ui_action(&action, &context)
                .await
                .unwrap_err(),
        ] {
            assert!(matches!(error, crate::Error::DeviceUnauthorized));
            assert!(!error.is_transient());
            assert!(!error.to_string().contains("private"));
        }
    };
    tokio::join!(serve, exercise);
}
