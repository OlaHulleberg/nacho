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

fn set_identity(payload: &Value, view: &mut Value) -> Option<Value> {
    let expected = payload["expected_git_identity_revision"].as_u64();
    if expected != view["git_identity_revision"].as_u64() {
        return None;
    }
    let name = payload.get("git_name").and_then(Value::as_str);
    let email = payload.get("git_email").and_then(Value::as_str);
    view["git_name_override"] = name.map_or(Value::Null, |value| json!(value));
    view["git_email_override"] = email.map_or(Value::Null, |value| json!(value));
    view["git_identity"]["name"] = json!(name.unwrap_or("Octo Cat"));
    view["git_identity"]["email"] =
        json!(email.unwrap_or("octocat@users.noreply.github.com"));
    view["git_identity_revision"] =
        json!(view["git_identity_revision"].as_u64().unwrap_or_default() + 1);
    Some(json!({"ok":true,"data":*view}))
}

fn set_coauthor(payload: &Value, view: &mut Value) -> Option<Value> {
    let expected = payload["expected_git_identity_revision"].as_u64();
    if expected != view["git_identity_revision"].as_u64() {
        return None;
    }
    view["coauthor_commits"] = json!(payload["coauthor_commits"].as_bool().unwrap_or(true));
    view["git_identity_revision"] =
        json!(view["git_identity_revision"].as_u64().unwrap_or_default() + 1);
    Some(json!({"ok":true,"data":*view}))
}

fn identity_action(action: &str, payload: &Value, view: &mut Value) -> Option<Value> {
    let result = match action {
        "set-git-identity" => set_identity(payload, view),
        "set-coauthor" => set_coauthor(payload, view),
        _ => return None,
    };
    Some(result.unwrap_or_else(|| {
        json!({
            "ok":false,"message":"GitHub settings changed.",
            "data":{"error":"conflict"}
        })
    }))
}

impl Default for Runtime {
    fn default() -> Self {
        Self(Mutex::new(
            json!({"connected":true,"account":"octocat","auth_mode":"app_installation",
            "credential_generation":3,"policy_revision":7,"policy":"full_access","repo_policies":[],
            "git_identity":{"name":"Octo Cat","email":"octocat@users.noreply.github.com"},
            "git_identity_revision":1,"coauthor_commits":true}),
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
        if let Some(result) = identity_action(action, payload, &mut view) {
            return Ok(result);
        }
        if let Some(result) = device_action(action, payload, &mut view) {
            return result;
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
                view["git_name_override"] = Value::Null;
                view["git_email_override"] = Value::Null;
                view["git_identity"] =
                    json!({"name":"Nacho","email":"nacho@local"});
                view["coauthor_commits"] = json!(true);
                view["git_identity_revision"] =
                    json!(view["git_identity_revision"].as_u64().unwrap_or_default() + 1);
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

fn device_action(action: &str, _payload: &Value, view: &mut Value) -> Option<Result<Value, HostError>> {
    match action {
        "device-start" => {
            view["connected"] = json!(false);
            view["device_flow"] = json!({
                "user_code": "ABCD-1234",
                "verification_uri": "https://github.com/login/device",
                "expires_at_ms": 4_102_444_800_000u64
            });
            Some(Ok(json!({"ok":true,"data":*view})))
        }
        "device-poll" => {
            if view["device_flow"].is_null() {
                return Some(Ok(json!({
                    "ok":false,
                    "message":"No GitHub sign-in is in progress.",
                    "data":{"error":"invalid_request"}
                })));
            }
            let generation = view["credential_generation"].as_u64().unwrap_or_default() + 1;
            view["device_flow"] = Value::Null;
            view["connected"] = json!(true);
            view["auth_mode"] = json!("app_user");
            view["account"] = json!("octocat");
            view["warning"] = Value::Null;
            view["credential_generation"] = json!(generation);
            Some(Ok(json!({"ok":true,"data":*view})))
        }
        "device-cancel" => {
            view["device_flow"] = Value::Null;
            Some(Ok(json!({"ok":true,"data":*view})))
        }
        "check-installation" => {
            view["warning"] = Value::Null;
            Some(Ok(json!({"ok":true,"data":*view})))
        }
        _ => None,
    }
}
