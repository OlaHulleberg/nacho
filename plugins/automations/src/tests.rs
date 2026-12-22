#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic, clippy::too_many_lines)]

use std::collections::BTreeMap;
use std::sync::Mutex;

use nacho_contracts::services;
use nacho_contracts::tools::InvokeToolReq;
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture};
use crate::model::{Action, CreateInput, Status};
use crate::schedule::{Trigger, first_run, next_run};

mod listeners;

const NOW: u64 = 1_700_000_000_000;

#[derive(Default)]
struct FakeHost {
    kv: Mutex<BTreeMap<(String, String), Value>>,
    code_output: Mutex<(i32, String, String)>,
    code_requests: Mutex<Vec<Value>>,
    sent: Mutex<Vec<Value>>,
    timers: Mutex<Vec<Value>>,
    time_offset: std::sync::atomic::AtomicU64,
    fail_dispatch: bool,
    fail_sync: std::sync::atomic::AtomicBool,
    syncs: Mutex<Vec<Value>>,
    running: bool,
    steer: Mutex<Vec<Value>>,
    cancelled: Mutex<Vec<Value>>,
    emitted: Mutex<Vec<(String, Value)>>,
}

impl FakeHost {
    fn set_code(&self, exit_code: i32, stdout: &str, stderr: &str) {
        *self.code_output.lock().unwrap() = (exit_code, stdout.to_owned(), stderr.to_owned());
    }

    fn handle_storage(&self, method: &str, input: Value) -> Result<Value, HostError> {
        match method {
            "kv_get" => {
                let key = (
                    input["namespace"].as_str().unwrap_or_default().to_owned(),
                    input["key"].as_str().unwrap_or_default().to_owned(),
                );
                let value = self.kv.lock().unwrap().get(&key).cloned().unwrap_or(Value::Null);
                Ok(json!({ "value": value }))
            }
            "kv_put" => {
                let key = (
                    input["namespace"].as_str().unwrap_or_default().to_owned(),
                    input["key"].as_str().unwrap_or_default().to_owned(),
                );
                self.kv.lock().unwrap().insert(key, input["value"].clone());
                Ok(Value::Null)
            }
            "kv_compare_put" => {
                let key = (
                    input["namespace"].as_str().unwrap_or_default().to_owned(),
                    input["key"].as_str().unwrap_or_default().to_owned(),
                );
                let expected = input.get("expected").cloned().unwrap_or(Value::Null);
                let current = self.kv.lock().unwrap().get(&key).cloned().unwrap_or(Value::Null);
                let same = match (&expected, &current) {
                    (Value::Null, Value::Null) => true,
                    (left, right) => left == right,
                };
                if same {
                    self.kv.lock().unwrap().insert(key, input["value"].clone());
                    Ok(Value::Bool(true))
                } else {
                    Ok(Value::Bool(false))
                }
            }
            "kv_delete" => {
                let key = (
                    input["namespace"].as_str().unwrap_or_default().to_owned(),
                    input["key"].as_str().unwrap_or_default().to_owned(),
                );
                self.kv.lock().unwrap().remove(&key);
                Ok(Value::Null)
            }
            "kv_list" => {
                let namespace = input["namespace"].as_str().unwrap_or_default();
                let prefix = input["prefix"].as_str().unwrap_or_default();
                let entries: Vec<Value> = self
                    .kv
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|((ns, key), _)| ns == namespace && key.starts_with(prefix))
                    .map(|((_, key), value)| json!({ "key": key, "value": value }))
                    .collect();
                Ok(json!({ "entries": entries }))
            }
            other => Err(HostError::new("unknown_method", other)),
        }
    }
}

impl Host for FakeHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        let output = match service {
            services::STORAGE => self.handle_storage(method, input),
            services::TIMER if method == "schedule" => {
                self.timers.lock().unwrap().push(input);
                Ok(json!({ "timer_id": "automations:tick", "delay_ms": 1000 }))
            }
            services::TIMER if method == "cancel" => {
                self.cancelled.lock().unwrap().push(input);
                Ok(json!({ "cancelled": true }))
            }
            services::CODEMODE if method == "run" => {
                self.code_requests.lock().unwrap().push(input);
                let (exit_code, stdout, stderr) = self.code_output.lock().unwrap().clone();
                Ok(json!({
                    "stdout": stdout,
                    "stderr": stderr,
                    "exit_code": exit_code,
                    "files_modified": [],
                    "files_deleted": [],
                    "backend_used": "isolate"
                }))
            }
            services::GITHUB if method == "submit_listener" => {
                return Box::pin(async move {
                    let result =
                        crate::listener::apply(self, json!({"plan":input["arguments"]})).await?;
                    Ok(json!(crate::tools::ok_json("Synced".into(), &result)))
                });
            }
            services::GITHUB if method == "sync_hook" => {
                self.syncs.lock().unwrap().push(input.clone());
                if self.fail_sync.load(std::sync::atomic::Ordering::Relaxed) {
                    Err(HostError::new("github_webhook", "Webhooks: write required"))
                } else {
                    Ok(json!({"hook_id":42,"deleted":input["delete"]}))
                }
            }
            services::RUNTIMES if method == "steer" => {
                self.steer.lock().unwrap().push(input);
                Ok(json!({"queued": 1}))
            }
            services::RUNTIMES if method == "turn_status" => {
                Ok(json!({ "session_id": "thread-1", "running": self.running, "step": 0 }))
            }
            services::ORCHESTRATION if method == "send_to_thread" => {
                self.sent.lock().unwrap().push(input);
                if self.fail_dispatch {
                    return Box::pin(async { Err(HostError::new("offline", "Offline")) });
                }
                Ok(json!({ "thread_id": "thread-1", "dispatched": true }))
            }
            services::TOOLS => Ok(Value::Null),
            _ => Err(HostError::new(
                "service_not_found",
                format!("not found: {service}.{method}"),
            )),
        };
        Box::pin(async move { output })
    }

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<(), HostError>> {
        self.emitted.lock().unwrap().push((topic.to_owned(), data));
        Box::pin(async { Ok(()) })
    }

    fn now_ms(&self) -> u64 {
        NOW + self.time_offset.load(std::sync::atomic::Ordering::Relaxed)
    }
}

fn run<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}

fn monitor_input(every_ms: u64) -> CreateInput {
    CreateInput {
        kind: "monitor".to_owned(),
        name: "CI watch".to_owned(),
        target_session_id: Some("thread-1".to_owned()),
        trigger: Trigger::Every { every_ms },
        action: None,
        prompt: Some("CI changed: {{output}}".to_owned()),
        code: Some("console.log('failed')".to_owned()),
        language: None,
        enabled: true,
        max_runs: None,
        expires_at_ms: None,
    }
}

#[test]
fn code_monitor_prints_to_trigger_model_and_quiet_output_does_not() {
    let host = FakeHost::default();
    let created = run(api::create(&host, "thread-1", monitor_input(10_000))).unwrap();
    assert_eq!(created.status, Status::Active);
    assert_eq!(created.next_run_at_ms, Some(NOW + 10_000));
    assert!(matches!(created.action, Action::Code { .. }));
    let mut due = created.clone();
    due.next_run_at_ms = Some(NOW);
    run(crate::store::save(&host, &due)).unwrap();
    host.set_code(0, "failed check", "");
    run(api::tick(&host));
    let sent = host.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["thread_id"], "thread-1");
    assert_eq!(sent[0]["automation"], json!({
        "kind":"monitor", "name":"CI watch", "id":created.id
    }));
    assert!(sent[0]["message"].as_str().unwrap().contains("failed check"));
    let stored = run(api::list_all(&host)).unwrap();
    assert_eq!(stored[0].last_status.as_deref(), Some("triggered"));
    assert_eq!(stored[0].run_count, 1);
    assert_eq!(stored[0].next_run_at_ms, Some(NOW + 10_000));
    host.set_code(0, "   ", "");
    let mut item = run(api::list_all(&host)).unwrap().remove(0);
    item.next_run_at_ms = Some(NOW);
    run(crate::store::save(&host, &item)).unwrap();
    run(api::tick(&host));
    assert_eq!(host.sent.lock().unwrap().len(), 1);
    let stored = run(api::list_all(&host)).unwrap();
    assert_eq!(stored[0].last_status.as_deref(), Some("quiet"));
    assert_eq!(stored[0].run_count, 2);
}

#[test]
fn schedule_prompt_runs_once_and_pause_resume_delete_work() {
    let host = FakeHost::default();
    let input = CreateInput {
        kind: "schedule".to_owned(),
        name: "Morning".to_owned(),
        target_session_id: None,
        trigger: Trigger::At {
            run_at_ms: NOW + 500,
        },
        action: None,
        prompt: Some("Check inbox".to_owned()),
        code: None,
        language: None,
        enabled: true,
        max_runs: None,
        expires_at_ms: None,
    };
    let created = run(api::create(&host, "thread-1", input)).unwrap();
    let mut item = created.clone();
    item.next_run_at_ms = Some(NOW);
    run(crate::store::save(&host, &item)).unwrap();
    let paused = run(api::pause(&host, &created.id)).unwrap();
    assert_eq!(paused.status, Status::Paused);
    run(api::tick(&host));
    assert!(host.sent.lock().unwrap().is_empty());
    let resumed = run(api::resume_automation(&host, &created.id)).unwrap();
    assert_eq!(resumed.status, Status::Active);
    run(api::tick(&host));
    assert_eq!(host.sent.lock().unwrap().len(), 1);
    let stored = run(api::list_all(&host)).unwrap();
    assert_eq!(stored[0].status, Status::Done);
    assert_eq!(host.sent.lock().unwrap()[0]["automation"]["kind"], "schedule");
    assert_eq!(stored[0].run_count, 1);
    assert!(host.cancelled.lock().unwrap().iter().any(|request| {
        request["timer_id"] == json!("automations:tick")
    }));
    run(api::delete(&host, &created.id)).unwrap();
    assert!(run(api::list_all(&host)).unwrap().is_empty());
}

#[test]
fn tools_create_list_update_and_run_monitor() {
    let host = FakeHost::default();
    let create = InvokeToolReq {
        session_id: "thread-1".to_owned(),
        tool_name: "monitor_create".to_owned(),
        arguments: json!({
            "name": "Disk",
            "code": "console.log('disk full')",
            "every_ms": 60000
        }),
        invocation: None,
    };
    let result = run(crate::tools::invoke_tool(&host, create)).unwrap();
    assert!(result.ok);
    let created: Value = serde_json::from_str(&result.output).unwrap();
    let id = created["id"].as_str().unwrap().to_owned();
    assert_eq!(created["kind"], "monitor");
    let list = run(crate::tools::invoke_tool(
        &host,
        InvokeToolReq {
            session_id: "thread-1".to_owned(),
            tool_name: "monitor_list".to_owned(),
            arguments: json!({}),
            invocation: None,
        },
    ))
    .unwrap();
    assert!(list.output.contains(&id));
    host.set_code(0, "disk full", "");
    let updated = run(crate::tools::invoke_tool(
        &host,
        InvokeToolReq {
            session_id: "thread-1".to_owned(),
            tool_name: "monitor_update".to_owned(),
            arguments: json!({ "id": id, "name": "Disk space", "enabled": false }),
            invocation: None,
        },
    ))
    .unwrap();
    assert!(updated.output.contains("Disk space"));
    let ran = run(crate::tools::invoke_tool(
        &host,
        InvokeToolReq {
            session_id: "thread-1".to_owned(),
            tool_name: "monitor_run_now".to_owned(),
            arguments: json!({ "id": id }),
            invocation: None,
        },
    ))
    .unwrap();
    assert!(ran.output.contains("triggered"));
    assert_eq!(host.sent.lock().unwrap().len(), 1);
}

#[test]
fn trigger_schedule_math_supports_interval_at_and_cron() {
    let at = Trigger::At {
        run_at_ms: NOW + 5,
    };
    assert_eq!(first_run(&at, NOW), Some(NOW + 5));
    assert_eq!(next_run(&at, Some(NOW + 5), NOW + 5), None);
    let every = Trigger::Every { every_ms: 10_000 };
    assert_eq!(first_run(&every, NOW), Some(NOW + 10_000));
    assert_eq!(next_run(&every, Some(NOW), NOW + 25_000), Some(NOW + 30_000));
    let cron = Trigger::Cron {
        expression: "0 9 * * 1-5".to_owned(),
    };
    cron.validate().unwrap();
    let first = first_run(&cron, NOW).unwrap();
    assert!(first > NOW && first.is_multiple_of(60_000));
    let bad = Trigger::Cron {
        expression: "not a cron".to_owned(),
    };
    assert!(bad.validate().is_err());
    let weekend = Trigger::Cron {
        expression: "0 9 * * 1-5".to_owned(),
    };
    assert_eq!(
        first_run(&weekend, 1_700_215_200_000),
        Some(1_700_470_800_000)
    );
    let day15 = Trigger::Cron {
        expression: "0 9 15 * *".to_owned(),
    };
    assert_eq!(
        first_run(&day15, 1_700_000_000_000),
        Some(1_700_038_800_000)
    );
    assert_eq!(
        next_run(&day15, Some(1_700_038_800_000), 1_700_042_400_000),
        Some(1_702_630_800_000)
    );
}

#[test]
fn updates_validate_text_and_update_language_independently() {
    let mut item = run(api::create(
        &FakeHost::default(),
        "thread-1",
        CreateInput {
            kind: "monitor".to_owned(),
            name: "Code".to_owned(),
            target_session_id: None,
            trigger: Trigger::Every { every_ms: 10_000 },
            action: None,
            prompt: None,
            code: Some("console.log('x')".to_owned()),
            language: None,
            enabled: true,
            max_runs: None,
            expires_at_ms: None,
        },
    ))
    .unwrap();
    let update = crate::model::UpdateInput {
        id: item.id.clone(),
        name: None,
        trigger: None,
        prompt: None,
        code: None,
        language: Some("typescript".to_owned()),
        enabled: None,
        max_runs: None,
        expires_at_ms: None,
        target_session_id: None,
    };
    crate::model::apply_update(&mut item, update, NOW).unwrap();
    assert!(matches!(
        &item.action,
        Action::Code { language, .. } if language == "typescript"
    ));
    for (prompt, code, expected) in [
        (Some("   ".to_owned()), None, "invalid_prompt"),
        (None, Some("  ".to_owned()), "invalid_code"),
    ] {
        let update = crate::model::UpdateInput {
            id: item.id.clone(),
            name: None,
            trigger: None,
            prompt,
            code,
            language: None,
            enabled: None,
            max_runs: None,
            expires_at_ms: None,
            target_session_id: None,
        };
        let error = crate::model::apply_update(&mut item, update, NOW).unwrap_err();
        assert_eq!(error.code, expected);
    }
}

#[test]
fn default_monitor_prompt_does_not_reexpand_placeholders_in_output() {
    let output = "literal {{output}} and {name}";
    let rendered = crate::model::render_prompt(None, "Watch", output);
    assert_eq!(rendered.matches(output).count(), 1);
    assert!(rendered.contains(output));
    let custom = crate::model::render_prompt(Some("Watch {{name}}: {{output}}"), "Watch", output);
    assert!(custom.starts_with("Watch Watch: literal {{output}} and {name}"));
}
