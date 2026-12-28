#![allow(clippy::unwrap_used)]

use std::time::Duration;

use nacho_contracts::services;
use nacho_host_local::boot_full_kernel;
use nacho_kernel::{Kernel, Payload};
use serde_json::{Value, json};

async fn call(kernel: &Kernel, service: &str, method: &str, input: Value) -> Value {
    kernel
        .call_service(service, method, Payload::json(&input).unwrap())
        .await
        .unwrap()
        .parse_json()
        .unwrap()
}

async fn setup(kernel: &Kernel, mode: &str) {
    call(
        kernel,
        services::SESSION,
        "create_session",
        json!({"id":"news","title":"Headlines"}),
    )
    .await;
    call(kernel,services::LOOP,"run_turn",json!({
        "session_id":"news","prompt":"hello","model_config":{"provider":"mock","model":"test","permission_mode":mode}
    })).await;
}

async fn invoke(kernel: &Kernel, name: &str, args: Value) -> Value {
    call(
        kernel,
        services::TOOLS,
        "invoke",
        json!({
            "session_id":"news","tool_name":name,"arguments":args,
            "invocation":{"external":true,"call_id":name}
        }),
    )
    .await
}

async fn tool(kernel: &Kernel, name: &str, args: Value) -> Value {
    let result = invoke(kernel, name, args).await;
    assert_eq!(result["ok"], true, "{result}");
    serde_json::from_str(result["output"].as_str().unwrap()).unwrap()
}

async fn turns(kernel: &Kernel) -> usize {
    let log = call(
        kernel,
        services::SESSION,
        "get_events",
        json!({"session_id":"news","after_seq":0}),
    )
    .await;
    log["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "user_message")
        .count()
}

#[tokio::test(flavor = "multi_thread")]
async fn timer_wakes_a_thread_only_when_code_requests_it() {
    let (kernel, _rpc) = boot_full_kernel(None).await.unwrap();
    setup(&kernel, "full_access").await;
    let before = turns(&kernel).await;
    let code = r#"
        if (event.source !== 'timer') throw Error('wrong event');
        const {thread_id, run_count} = event.payload;
        const latest = run_count === 1 ? 'old' : 'new';
        const previous = await fs.read('headlines');
        if (previous === latest) return 'unchanged';
        fs.write('headlines', latest);
        console.log('not a prompt');
        if (!previous) return 'baseline';
        await tools.launch_thread({title:'Review headlines', provider_id:'mock', model:'test', message:'Review the latest news'});
        await tools.send_to_thread({thread_id, message:'New headline'});
    "#;
    let timer = tool(
        &kernel,
        "timer_create",
        json!({"name":"News","code":code,"every_ms":600000}),
    )
    .await;
    let args = json!({"id":timer["id"]});
    let baseline = tool(&kernel, "timer_run_now", args.clone()).await;
    assert_eq!(baseline["last_status"], "completed", "{baseline}");
    assert_eq!(turns(&kernel).await, before);
    assert_eq!(
        tool(&kernel, "read_mailbox", json!({})).await["messages"],
        json!([])
    );
    for _ in 0..2 {
        let result = tool(&kernel, "timer_run_now", args.clone()).await;
        assert_eq!(result["last_status"], "completed", "{result}");
    }
    let mail = tool(&kernel, "read_mailbox", json!({})).await;
    assert_eq!(mail["messages"].as_array().unwrap().len(), 1, "{mail}");
    assert_eq!(mail["remaining"], 0);
    assert_eq!(mail["messages"][0]["message"], "New headline");
    let threads = tool(&kernel, "list_threads", json!({"query":"Review headlines"})).await;
    assert_eq!(threads["threads"].as_array().unwrap().len(), 1, "{threads}");
    tool(&kernel, "timer_delete", args).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn supervised_one_shot_waits_for_the_actual_decision_then_fires() {
    let (kernel, _rpc) = boot_full_kernel(None).await.unwrap();
    setup(&kernel, "supervised").await;
    let result=invoke(&kernel,"timer_create",json!({
        "name":"Check","delay_ms":50,
        "code":"if ((await tools.timer_list({})).automations.length !== 1) throw Error('wrong owner'); return 'quiet';"
    })).await;
    let id = &result["pending"]["request_id"];
    assert!(id.is_string(), "{result}");
    assert_eq!(
        tool(&kernel, "timer_list", json!({})).await["automations"],
        json!([])
    );
    let decision = json!({"request_id":id,"action_id":"accept"});
    assert!(
        kernel
            .call_service(
                services::AUTOMATIONS,
                "resolve_timer",
                Payload::json(&decision).unwrap()
            )
            .await
            .is_err()
    );
    let accepted = call(&kernel, services::DECISIONS, "resolve", decision).await;
    assert_eq!(accepted["status"], "resolved", "{accepted}");
    let mut timer = Value::Null;
    for _ in 0..100 {
        timer = tool(&kernel, "timer_list", json!({})).await["automations"][0].clone();
        if timer["last_status"] == "completed" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(timer["status"], "done", "{timer}");
    assert_eq!(timer["last_status"], "completed", "{timer}");
    assert_eq!(timer["run_count"], 1);
}
