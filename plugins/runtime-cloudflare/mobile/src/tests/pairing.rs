use super::{Client, Code, Credentials, enroll};
use crate::tests::{Worker, token};
use serde_json::{Value, json};

fn valid_code() -> Value {
    json!({
        "origin": "https://HOST.Example:443/",
        "challenge_id": "1234567890abcdef",
        "nonce": "pair-once",
    })
}

#[test]
fn preview_only_accepts_an_unambiguous_https_origin() {
    let mut code = valid_code();
    assert_eq!(
        Client::pairing_origin(&code.to_string()).unwrap(),
        "https://host.example"
    );
    for origin in [
        "http://host.example",
        "https://user@host.example",
        "https://host.example?x",
        "https://host.example#x",
        "https://host.example:0",
        "https://host.example//",
        "https://host.example/../",
        "https://host.example/%2e",
        "https://127.0.0.1",
        "https://[::1]",
        "https://host.internal",
        "https://test.localhost.",
        "https://bad..host.example",
        "https://host.example\n",
        "https://x\\@host.example",
    ] {
        code["origin"] = json!(origin);
        assert!(
            Client::pairing_origin(&code.to_string()).is_err(),
            "{origin}"
        );
    }
}

#[test]
fn rejects_invalid_challenges_or_injected_secrets_before_network() {
    for (key, value) in [
        ("nonce", ""),
        ("nonce", "x\ny"),
        ("challenge_id", "short"),
        ("challenge_id", "invalid/slash/0123456789"),
        ("bootstrap_token", "secret"),
    ] {
        let mut code = valid_code();
        code[key] = json!(value);
        assert!(Client::pairing_origin(&code.to_string()).is_err());
    }
    for token in ["", "bogus", "Bearer ndev_abc", "ndev_a\nx"] {
        let credentials = Credentials {
            device_id: None,
            origin: "https://host.example".into(),
            token: token.into(),
        };
        assert!(Client::new(credentials).is_err());
    }
}

#[tokio::test]
async fn enrollment_sends_only_the_challenge_then_authenticates_health() {
    let worker = Worker::new().await;
    let (_, code) = Code::parse(&valid_code().to_string()).unwrap();
    let serve = async {
        let request = worker.request("POST /sync/enroll").await;
        assert_eq!(
            request.body,
            json!({
                "device_name":"Nacho Android","challenge_id":"1234567890abcdef","nonce":"pair-once"
            })
        );
        request
            .json(json!({"device_token":token(),"device_id":"dev_1234567890abcdef","rev":4}))
            .await;
        worker
            .request("GET /health")
            .await
            .json(json!({
                "ok":true, "worker_api":6, "capabilities":["account_sync_v1"]
            }))
            .await;
    };
    let (result, ()) = tokio::join!(enroll(worker.client.origin.clone(), code), serve);
    let credentials = result.unwrap();
    assert_eq!(credentials.token, token());
    assert_eq!(
        credentials.device_id.as_deref(),
        Some("dev_1234567890abcdef")
    );
    assert_eq!(
        credentials.origin,
        worker.client.origin.origin().ascii_serialization()
    );
}

#[tokio::test]
async fn no_retry_or_secret_leak_on_used_or_expired_code() {
    let worker = Worker::new().await;
    let (_, code) = Code::parse(&valid_code().to_string()).unwrap();
    let serve = async {
        worker
            .request("POST /sync/enroll")
            .await
            .respond("401 Unauthorized", "application/json", "pair-once")
            .await;
    };
    let (result, ()) = tokio::join!(enroll(worker.client.origin.clone(), code), serve);
    assert!(!matches!(result, Err(crate::Error::DeviceUnauthorized)));
    let message = result.err().unwrap().to_string();
    assert!(message.contains("Pair again"));
    assert!(!message.contains("pair-once"));
}

#[tokio::test]
async fn pairing_rejects_worker_without_account_sync() {
    let worker = Worker::new().await;
    let (_, code) = Code::parse(&valid_code().to_string()).unwrap();
    let serve = async {
        worker
            .request("POST /sync/enroll")
            .await
            .json(json!({"device_token":token(),"device_id":"dev_1234567890abcdef"}))
            .await;
        worker
            .request("GET /health")
            .await
            .json(json!({"ok":true, "worker_api":6, "capabilities":["device_ui_v1"]}))
            .await;
    };
    let (result, ()) = tokio::join!(enroll(worker.client.origin.clone(), code), serve);
    assert!(
        result
            .err()
            .unwrap()
            .to_string()
            .contains("Update Nacho Cloud")
    );
}

#[test]
fn legacy_credentials_round_trip_without_id() {
    let old = json!({"origin":"https://cloud.example","token":token()});
    let credentials: Credentials = serde_json::from_value(old.clone()).unwrap();
    assert!(credentials.device_id.is_none());
    assert_eq!(serde_json::to_value(credentials).unwrap(), old);
}
