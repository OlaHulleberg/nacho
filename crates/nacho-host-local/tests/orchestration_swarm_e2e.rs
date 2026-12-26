#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::too_many_lines,
    clippy::panic
)]

use nacho_contracts::orchestration::{
    DelegateTaskRes, LaunchThreadRes, ReadThreadRes, SendThreadRes, TaskStatusRes, WaitThreadRes,
    WorkState,
};
use nacho_contracts::services;
use nacho_contracts::swarm::{
    SwarmAddRes, SwarmBoard, SwarmKillRes, SwarmMemberState, SwarmPostRes, SwarmReadRes,
    SwarmStatusRes,
};
use nacho_contracts::tools::{InvokeToolReq, InvokeToolRes, ListToolsRes};
use nacho_host_local::server::boot_full_kernel;
use nacho_kernel::{Kernel, Payload};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

async fn call_json<T: DeserializeOwned>(
    kernel: &Kernel,
    service: &str,
    method: &str,
    body: Value,
) -> T {
    let output = kernel
        .call_service(service, method, Payload::json(&body).unwrap())
        .await
        .unwrap();
    output.parse_json().unwrap()
}

async fn invoke_tool(
    kernel: &Kernel,
    session_id: &str,
    tool_name: &str,
    args: Value,
) -> InvokeToolRes {
    call_json(
        kernel,
        services::TOOLS,
        "invoke",
        serde_json::to_value(InvokeToolReq {
            session_id: session_id.to_owned(),
            tool_name: tool_name.to_owned(),
            arguments: args,
            invocation: None,
        })
        .unwrap(),
    )
    .await
}

async fn tool_names(kernel: &Kernel) -> Vec<String> {
    let tools: ListToolsRes = call_json(kernel, services::TOOLS, "list_defs", Value::Null).await;
    tools.tools.into_iter().map(|t| t.name).collect()
}

#[path = "orchestration/transfer.rs"]
mod transfer;

async fn verify_orchestration(kernel: &Kernel) {
    let delegated_tool = invoke_tool(
        kernel,
        "root-e2e",
        "delegate_task",
        json!({
            "task": "Verify orchestration pipeline",
            "role": "research",
            "provider_id": "mock",
            "model": "mock-model"
        }),
    )
    .await;
    assert!(delegated_tool.ok);
    let delegated: DelegateTaskRes = serde_json::from_str(&delegated_tool.output).unwrap();
    assert_eq!(delegated.task.work_state, WorkState::Working);
    assert!(!delegated.task.delivered);
    wait_for_thread(kernel, &delegated.task.child_session_id).await;
    let status_tool = invoke_tool(
        kernel,
        "root-e2e",
        "task_status",
        json!({ "task_id": &delegated.task.task_id }),
    )
    .await;
    let status: TaskStatusRes = serde_json::from_str(&status_tool.output).unwrap();
    assert_eq!(status.task.work_state, WorkState::ResultAvailable);
    verify_threads(kernel).await;
}

async fn wait_for_thread(kernel: &Kernel, id: &str) {
    let tool = invoke_tool(
        kernel,
        "root-e2e",
        "wait_thread",
        json!({ "thread_id": id, "until_delegated_work_settled": true }),
    )
    .await;
    let waited: WaitThreadRes = serde_json::from_str(&tool.output).unwrap();
    assert!(waited.settled);
}

async fn verify_threads(kernel: &Kernel) {
    let launched_tool = invoke_tool(
        kernel,
        "root-e2e",
        "launch_thread",
        json!({
            "title": "Independent thread",
            "message": "Hello from coordinator",
            "provider_id": "mock",
            "model": "mock-model"
        }),
    )
    .await;
    let launched: LaunchThreadRes = serde_json::from_str(&launched_tool.output).unwrap();
    assert!(launched.started && launched.summary.is_none());
    wait_for_thread(kernel, &launched.session.id).await;
    let sent_tool = invoke_tool(
        kernel,
        "root-e2e",
        "send_to_thread",
        json!({
            "thread_id": &launched.session.id,
            "message": "Follow-up question"
        }),
    )
    .await;
    let sent: SendThreadRes = serde_json::from_str(&sent_tool.output).unwrap();
    assert!(sent.dispatched && sent.summary.is_none());
    wait_for_thread(kernel, &launched.session.id).await;
    let read_tool = invoke_tool(
        kernel,
        "root-e2e",
        "read_thread",
        json!({ "thread_id": &launched.session.id }),
    )
    .await;
    let read: ReadThreadRes = serde_json::from_str(&read_tool.output).unwrap();
    verify_mailbox(kernel, &launched.session.id, &read).await;
    verify_thread_archive(kernel, &launched.session.id, &read).await;
}

async fn verify_mailbox(kernel: &Kernel, id: &str, read: &ReadThreadRes) {
    assert_eq!(read.page.returned, read.events.len());
    let prompts: Vec<_> = read.events.iter().filter(|e| e.kind == "user_message").collect();
    assert_eq!(prompts.len(), 2);
    assert_eq!(prompts[0].payload["content"], "Hello from coordinator");
    let wake = prompts[1].payload["content"].as_str().unwrap();
    assert!(wake.contains("1 unread message") && wake.contains("read_mailbox"));
    assert!(!wake.contains("Follow-up question"));
    let inbox = invoke_tool(kernel, id, "read_mailbox", json!({})).await;
    let mail: Value = serde_json::from_str(&inbox.output).unwrap();
    assert_eq!(mail["remaining"], 0);
    assert_eq!(mail["messages"][0]["message"], "Follow-up question");
    assert_eq!(mail["messages"][0]["agent"]["session_id"], "root-e2e");
    for prompt in prompts {
        assert_eq!(prompt.payload["agent"], json!({"session_id":"root-e2e","title":"Root E2E"}));
        assert!(prompt.payload.get("automation").is_none());
    }
}

async fn assert_sidebar_archive(kernel: &Kernel, id: &str, archived: bool) {
    kernel.drain_events().await;
    let snapshot: Value = call_json(kernel, services::UI, "get_snapshot", Value::Null).await;
    let tree = snapshot.to_string();
    assert_eq!(tree.contains(&format!("thread-archive-{id}")), !archived);
    assert_eq!(tree.contains("sidebar-archived-toggle"), archived);
}

async fn verify_thread_archive(kernel: &Kernel, id: &str, before: &ReadThreadRes) {
    assert_sidebar_archive(kernel, id, false).await;
    for archived in [true, true, false, false] {
        let args = json!({ "thread_id": id, "archived": archived });
        let result = invoke_tool(kernel, "root-e2e", "set_thread_archived", args.clone()).await;
        assert!(result.ok, "{}", result.output);
        assert_eq!(serde_json::from_str::<Value>(&result.output).unwrap(), args);

        let read = invoke_tool(kernel, "root-e2e", "read_thread", json!({ "thread_id": id })).await;
        let after: ReadThreadRes = serde_json::from_str(&read.output).unwrap();
        assert_eq!(after.session.unwrap().archived, archived);
        assert!(!after.running);
        assert_eq!(json!(after.events), json!(before.events));

        let listed = invoke_tool(kernel, "root-e2e", "list_threads", json!({ "query": id })).await;
        let list: Value = serde_json::from_str(&listed.output).unwrap();
        assert_eq!(list["threads"][0]["session"]["archived"], archived);

        assert_sidebar_archive(kernel, id, archived).await;
    }
}

async fn verify_swarm(kernel: &Kernel) {
    let title_tool = invoke_tool(
        kernel,
        "root-e2e",
        "swarm_title",
        json!({ "title": "Release Audit" }),
    )
    .await;
    let board: SwarmBoard = serde_json::from_str(&title_tool.output).unwrap();
    assert_eq!(board.title, "Release Audit");
    let add_tool = invoke_tool(
        kernel,
        "root-e2e",
        "swarm_add",
        json!({
            "name": "worker",
            "brief": "Audit component",
            "tasks": ["kernel", "ui"],
            "provider_id": "mock",
            "model": "mock-model"
        }),
    )
    .await;
    let added: SwarmAddRes = serde_json::from_str(&add_tool.output).unwrap();
    assert_eq!(added.spawned.len(), 2);
    tokio::time::sleep(std::time::Duration::from_millis(120)).await;
    let post_tool = invoke_tool(
        kernel,
        "root-e2e",
        "swarm_post",
        json!({ "body": "@worker-1 share status with @worker-2" }),
    )
    .await;
    let posted: SwarmPostRes = serde_json::from_str(&post_tool.output).unwrap();
    assert_eq!(posted.message.mentions, vec!["worker-1", "worker-2"]);
    let read_swarm = invoke_tool(kernel, "root-e2e", "swarm_read", json!({})).await;
    let swarm_feed: SwarmReadRes = serde_json::from_str(&read_swarm.output).unwrap();
    assert_eq!(swarm_feed.page.returned, swarm_feed.messages.len());
    assert!(swarm_feed.messages.len() >= 3);
    let kill_tool = invoke_tool(kernel, "root-e2e", "swarm_kill", json!({ "name": "worker-2" })).await;
    let killed: SwarmKillRes = serde_json::from_str(&kill_tool.output).unwrap();
    assert!(killed.killed);
    let swarm_status = invoke_tool(kernel, "root-e2e", "swarm_status", json!({})).await;
    let status_res: SwarmStatusRes = serde_json::from_str(&swarm_status.output).unwrap();
    let w2 = status_res
        .board
        .unwrap()
        .members
        .into_iter()
        .find(|m| m.name == "worker-2")
        .unwrap();
    assert_eq!(w2.state, SwarmMemberState::Killed);
}

#[tokio::test]
async fn orchestration_and_swarm_work_end_to_end_and_unload_independently() {
    let (kernel, _rpc) = boot_full_kernel(None).await.unwrap();
    let names = tool_names(&kernel).await;
    assert!(names.contains(&"delegate_task".to_owned()));
    assert!(names.contains(&"swarm_add".to_owned()));
    let _ = kernel
        .call_service(
            services::SESSION,
            "create_session",
            Payload::json(&json!({ "id": "root-e2e", "title": "Root E2E" })).unwrap(),
        )
        .await
        .unwrap();
    verify_orchestration(&kernel).await;
    verify_swarm(&kernel).await;
    assert!(
        kernel
            .call_service(services::UI, "get_snapshot", Payload::empty())
            .await
            .is_ok()
    );
    let _ = kernel
        .call_service(
            services::KERNEL_CONTROL,
            "unload_plugin",
            Payload::json(&json!({ "plugin_id": "nacho.swarm" })).unwrap(),
        )
        .await
        .unwrap();
    let after_swarm = tool_names(&kernel).await;
    assert!(!after_swarm.contains(&"swarm_add".to_owned()));
    assert!(after_swarm.contains(&"delegate_task".to_owned()));
    assert!(
        kernel
            .call_service(services::UI, "get_snapshot", Payload::empty())
            .await
            .is_ok()
    );
    let _ = kernel
        .call_service(
            services::KERNEL_CONTROL,
            "unload_plugin",
            Payload::json(&json!({ "plugin_id": "nacho.orchestration" })).unwrap(),
        )
        .await
        .unwrap();
    let after_both = tool_names(&kernel).await;
    assert!(!after_both.contains(&"delegate_task".to_owned()));
    assert!(after_both.contains(&"read_file".to_owned()));
}
