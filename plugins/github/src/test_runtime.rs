#![allow(clippy::unwrap_used)]

use crate::host::HostError;
use serde_json::{Value, json};
use std::sync::Mutex;

pub(crate) fn runtimes() -> Value {
    json!({"runtimes":[{
        "id":"cloud","label":"Cloud","plugin_id":"test","service":"test.runtime",
        "icon":"","description":"","readiness":"ready","capabilities":["integration_settings_v1"]
    }]})
}

pub(crate) struct Runtime(pub Mutex<Value>);

impl Default for Runtime {
    fn default() -> Self {
        Self(Mutex::new(
            json!({"connected":true,"account":"octocat","auth_mode":"app_installation",
            "credential_generation":3,"policy_revision":7,"policy":"full_access","repo_policies":[]}),
        ))
    }
}

impl Runtime {
    pub fn call(
        &self,
        input: Value,
        http: impl FnOnce(Value) -> Result<Value, HostError>,
    ) -> Result<Value, HostError> {
        assert_eq!(input["integration"], "github");
        let mut view = self.0.lock().unwrap();
        let payload = &input["payload"];
        let action = input["action"].as_str().unwrap();
        if action == "status" {
            return Ok(json!({"ok":true,"data":*view}));
        }
        if payload["expected_generation"] != view["credential_generation"]
            || payload["expected_policy_revision"] != view["policy_revision"]
        {
            return Ok(
                json!({"ok":false,"message":"GitHub settings changed.","data":{"error":"conflict"}}),
            );
        }
        if action == "api-request" {
            assert!(payload.get("token").is_none() && payload.get("headers").is_none());
            let response = http(json!({
                "method":payload["method"],"headers":{},
                "url":format!("https://api.github.com{}",payload["relative_path"].as_str().unwrap()),
                "body":payload.get("body").map(Value::to_string)
            }))?;
            return Ok(json!({"ok":true,"data":response}));
        }
        match action {
            "connect" | "disconnect" | "reset" => {
                view["connected"] = json!(action == "connect");
                view["credential_generation"] =
                    json!(view["credential_generation"].as_u64().unwrap() + 1);
                if action == "connect" {
                    assert!(!payload["token"].as_str().unwrap().is_empty());
                }
                if action != "reset" {
                    return Ok(json!({"ok":true,"data":*view}));
                }
                view["policy"] = json!("full_access");
                view["repo_policies"] = json!([]);
            }
            "set-policy" => view["policy"] = payload["policy"].clone(),
            "set-repo-policy" => view["repo_policies"] = json!([payload["repo_policy"]]),
            "delete-repo-policy" => view["repo_policies"] = json!([]),
            _ => return Err(HostError::new("unknown_action", action)),
        }
        view["policy_revision"] = json!(view["policy_revision"].as_u64().unwrap() + 1);
        Ok(json!({"ok":true,"data":*view}))
    }
}
