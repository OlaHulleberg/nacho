use std::error::Error;

use nacho_contracts::services;
use nacho_host_local::server::boot_full_kernel;
use nacho_kernel::{Kernel, Payload};
use serde_json::{Value, json};

async fn seed(kernel: &Kernel) -> Result<(), Box<dyn Error>> {
    let checkpoint = json!({
    "session_id":"child","turn_id":7,"step":1,"max_steps":8,"messages":[],
    "model_config":{"provider":"mock","model":"mock-model"},
    "phase":{"phase":"completed","answer":"Persisted result"}
    });
    kernel
        .call_service(
            services::SESSION,
            "save_checkpoint",
            Payload::json(&json!({"session_id":"child","checkpoint":checkpoint}))?,
        )
        .await?;
    let task = json!({
    "task_id":"lost","parent_session_id":"parent","child_session_id":"child",
    "title":"Review","role":"review","task":"Review","depth":1,
    "work_state":"working","created_seq":1,"updated_seq":1
    });
    for (namespace, key, value) in [
        ("orchestration_meta", "seq", json!(1)),
        ("orchestration_meta", "executing:lost", json!(true)),
        ("orchestration_meta", "exec_claim:lost", json!(true)),
        ("orchestration_tasks", "lost", task),
    ] {
        kernel
            .call_service(
                services::STORAGE,
                "kv_put",
                Payload::json(&json!({"namespace":namespace,"key":key,"value":value}))?,
            )
            .await?;
    }
    Ok(())
}

#[tokio::test]
async fn delegated_task_self_heals_after_kernel_restart() -> Result<(), Box<dyn Error>> {
    let path = std::env::temp_dir().join(format!(
        "orchestration-restart-{}.sqlite",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&path);
    {
        let (kernel, _rpc) = boot_full_kernel(Some(&path)).await?;
        seed(&kernel).await?;
    }
    let (kernel, _rpc) = boot_full_kernel(Some(&path)).await?;
    let response = kernel
        .call_service(
            services::ORCHESTRATION,
            "task_status",
            Payload::json(&json!({"task_id":"lost"}))?,
        )
        .await?;
    let result: Value = response.parse_json()?;
    assert_eq!(result["task"]["work_state"], "result_available");
    assert_eq!(result["task"]["summary"], "Persisted result");
    let _ = std::fs::remove_file(&path);
    Ok(())
}
