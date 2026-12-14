use super::*;

struct Worker {
    status: u16,
    ready: bool,
    calls: Mutex<Vec<String>>,
}

impl Host for Worker {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        self.calls.lock().unwrap().push(method.to_owned());
        let result = match (service, method) {
            (services::HTTP, "request") => {
                assert!(input["url"].as_str().unwrap().ends_with("/limits"));
                json!({"status":self.status,"body":"{}","headers":{}})
            }
            ("service.runtime.cloudflare", "ui_action") => {
                assert_eq!(input["action_id"], "set_worker_secret");
                assert_eq!(
                    input["payload"],
                    json!({"name":"BOAT_API_KEY","value":"test-key"})
                );
                json!({"ok":true,"data":{"ok":true}})
            }
            (services::ACP_REMOTE, "list") => {
                assert_eq!(input["force"], true);
                json!({"hosts":[{"id":"boat","readiness":if self.ready{"ready"}else{"needs_setup"}}]})
            }
            _ => panic!("Unexpected call {service}.{method}"),
        };
        Box::pin(async move { Ok(result) })
    }
    fn emit<'a>(&'a self, _: &'a str, _: Value) -> HostFuture<'a, Result<(), HostError>> {
        Box::pin(async { Ok(()) })
    }
}

#[test]
fn verifies_before_upload_and_waits_for_worker_confirmation() {
    let mut host = Worker {
        status: 401,
        ready: false,
        calls: Mutex::default(),
    };
    let connect = |host: &Worker| {
        block_on(api::dispatch(
            host,
            SERVICE,
            "ui_action",
            json!({"action_id":"connect_worker","payload":{"api_key":"test-key"}}),
        ))
    };
    assert!(connect(&host).is_err());
    assert_eq!(*host.calls.lock().unwrap(), ["request"]);
    host.status = 200;
    assert_eq!(connect(&host).unwrap()["ok"], false);
    host.ready = true;
    let result = connect(&host).unwrap();
    assert_eq!(result["data"]["connected"], true);
    assert!(!result.to_string().contains("test-key"));
}
