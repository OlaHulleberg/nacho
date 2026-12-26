use super::*;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;

async fn project(kernel: &Kernel, path: &Path) -> Value {
    fs::create_dir_all(path).unwrap();
    let project: Value =
        call_json(kernel, services::PROJECTS, "register", json!({"path":path})).await;
    project["id"].clone()
}

async fn launch(kernel: &Kernel, root: &Path) -> String {
    let a = project(kernel, &root.join("a")).await;
    let b = project(kernel, &root.join("b")).await;
    for id in ["judge", "other"] {
        let _: Value = call_json(
            kernel,
            services::SESSION,
            "create_session",
            json!({"id":id}),
        )
        .await;
        let _: Value = call_json(
            kernel,
            services::PROJECTS,
            "bind_session",
            json!({"session_id":id,"project_id":a}),
        )
        .await;
    }
    let tool = invoke_tool(
        kernel,
        "judge",
        "launch_thread",
        json!({"title":"worker","project_id":b,"runtime_id":"local"}),
    )
    .await;
    assert!(tool.ok, "{}", tool.output);
    let launched: LaunchThreadRes = serde_json::from_str(&tool.output).unwrap();
    assert!(!launched.started);
    launched.session.id
}

fn args(id: &str, direction: &str, source: &str, path: &str, dest: &str) -> Value {
    json!({"thread_id":id,"direction":direction,"source":source,"source_path":path,"destination":dest})
}

async fn check(kernel: &Kernel, caller: &str, args: Value, success: bool) {
    let result = invoke_tool(kernel, caller, "transfer_thread_file", args).await;
    assert_eq!(result.ok, success, "{result:?}");
    if success {
        assert!(!result.output.contains("bytes_base64"));
        assert!(!result.output.contains("download_url"));
    }
}

async fn attachment(kernel: &Kernel, id: &str, root: &Path) {
    let file: Value = call_json(kernel, services::FILE_STORE, "put", json!({
        "scope_id":"judge","name":"input.zip","mime_type":"application/octet-stream","bytes_base64":"/wAB"
    })).await;
    let push = args(
        id,
        "push",
        "attachment",
        file["id"].as_str().unwrap(),
        "user.bin",
    );
    check(kernel, "judge", push.clone(), false).await;
    let _: Value = call_json(
        kernel,
        services::SESSION,
        "append_event",
        json!({
            "session_id":"judge","kind":"user_message","payload":{"attachments":[file]}
        }),
    )
    .await;
    check(kernel, "judge", push, true).await;
    assert_eq!(fs::read(root.join("b/user.bin")).unwrap(), [255, 0, 1]);
}

async fn output(kernel: &Kernel, id: &str, root: &Path) {
    let result = vec![0xf9; 600_123];
    fs::write(root.join("b/artifact"), &result).unwrap();
    let tool = invoke_tool(kernel, id, "attach_file", json!({"path":"artifact"})).await;
    assert!(tool.ok, "{tool:?}");
    let events: Value = call_json(
        kernel,
        services::SESSION,
        "get_events",
        json!({"session_id":id}),
    )
    .await;
    let event = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "assistant_attachment")
        .unwrap();
    let artifact = event["payload"]["id"].as_str().unwrap();
    fs::remove_file(root.join("b/artifact")).unwrap();
    check(
        kernel,
        "judge",
        args(id, "pull", "output", artifact, "artifact"),
        true,
    )
    .await;
    assert_eq!(fs::read(root.join("a/artifact")).unwrap(), result);
    check(
        kernel,
        "judge",
        args(id, "push", "output", artifact, "wrong-session"),
        false,
    )
    .await;
}

#[tokio::test]
async fn binary_transfer_round_trip_between_bound_threads() {
    let (kernel, _rpc) = boot_full_kernel(None).await.unwrap();
    let root = std::env::temp_dir().join(format!("transfer-{}", getrandom::u64().unwrap()));
    let id = launch(&kernel, &root).await;
    let original: Vec<u8> = (0..8_900_001).map(|i| i as u8).collect();
    fs::write(root.join("a/private.bin"), &original).unwrap();
    let push = args(&id, "push", "workspace", "private.bin", "in/input");
    check(&kernel, "other", push.clone(), false).await;
    check(&kernel, "judge", push.clone(), true).await;
    let mut received = fs::read(root.join("b/in/input")).unwrap();
    assert_eq!(Sha256::digest(&received), Sha256::digest(&original));
    received.reverse();
    fs::write(root.join("b/in/input"), &received).unwrap();
    check(&kernel, "judge", push, false).await;
    check(
        &kernel,
        "judge",
        args(&id, "pull", "container", "in/input", "results/data"),
        true,
    )
    .await;
    assert_eq!(
        Sha256::digest(fs::read(root.join("a/results/data")).unwrap()),
        Sha256::digest(received)
    );
    assert_eq!(fs::read(root.join("a/private.bin")).unwrap(), original);
    attachment(&kernel, &id, &root).await;
    output(&kernel, &id, &root).await;
    check(
        &kernel,
        "judge",
        args(&id, "push", "workspace", "private.bin", "../escaped"),
        false,
    )
    .await;
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&root, root.join("b/link")).unwrap();
        check(
            &kernel,
            "judge",
            args(&id, "push", "workspace", "private.bin", "link/escaped"),
            false,
        )
        .await;
        check(
            &kernel,
            "judge",
            args(&id, "pull", "workspace", "link/a/private.bin", "leak"),
            false,
        )
        .await;
    }
    fs::File::create(root.join("b/large"))
        .unwrap()
        .set_len(512 * 1024 * 1024 + 1)
        .unwrap();
    check(
        &kernel,
        "judge",
        args(&id, "pull", "workspace", "large", "large"),
        false,
    )
    .await;
    assert!(!root.join("escaped").exists());
    assert!(!root.join("a/large").exists());
    fs::remove_dir_all(root).unwrap();
}
