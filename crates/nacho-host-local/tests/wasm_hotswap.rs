use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use nacho_host_local::WasmtimeLoader;
use nacho_kernel::{Kernel, KernelError, Payload, PluginState};
use serde_json::json;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn build_wasm_plugin(plugin_dir: &str, artifact_name: &str, features: &[&str], out_tag: &str) -> Vec<u8> {
    let root = repo_root();
    let manifest = root.join("plugins").join(plugin_dir).join("Cargo.toml");
    let target_dir = root.join("target").join("wasm-test-builds").join(out_tag);

    let mut cmd = Command::new("cargo");
    cmd.args([
        "build",
        "--manifest-path",
        manifest.to_str().unwrap(),
        "--target",
        "wasm32-wasip2",
        "--target-dir",
        target_dir.to_str().unwrap(),
    ]);
    if !features.is_empty() {
        cmd.args(["--features", &features.join(",")]);
    }

    let output = cmd.output().expect("failed to invoke cargo for wasm plugin");
    assert!(
        output.status.success(),
        "failed to build wasm plugin {plugin_dir} ({out_tag}):\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );

    let wasm_path = target_dir
        .join("wasm32-wasip2")
        .join("debug")
        .join(format!("{artifact_name}.wasm"));
    std::fs::read(&wasm_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", wasm_path.display()))
}

#[tokio::test(flavor = "multi_thread")]
async fn wasm_reactive_di_hotswap_rollback_and_zero_leak() {
    let caller_wasm = build_wasm_plugin("example-caller", "example_caller", &[], "caller");
    let greeter_v1 = build_wasm_plugin("example-greeter", "example_greeter", &[], "greeter_v1");
    let greeter_v2 = build_wasm_plugin("example-greeter", "example_greeter", &["v2"], "greeter_v2");
    let greeter_broken = build_wasm_plugin(
        "example-greeter",
        "example_greeter",
        &["v2", "fail-mount"],
        "greeter_broken",
    );

    let loader = Arc::new(WasmtimeLoader::new(tokio::runtime::Handle::current()).unwrap());
    let kernel = Kernel::with_loader(loader);

    // 1. Load caller BEFORE greeter -> must stay Pending waiting for `service.greeter`.
    kernel.load_bytes(&caller_wasm, Payload::empty()).await.unwrap();
    let st1 = kernel.status();
    assert_eq!(st1.plugins.len(), 1);
    assert_eq!(
        st1.plugins[0].state,
        PluginState::Pending {
            missing: vec!["service.greeter".into()]
        }
    );
    assert!(st1.active_services.is_empty());

    // 2. Load greeter v1 -> caller automatically mounts and wires across WASM boundary.
    kernel.load_bytes(&greeter_v1, Payload::empty()).await.unwrap();
    let st2 = kernel.status();
    assert_eq!(
        st2.active_services,
        vec!["service.caller".to_string(), "service.greeter".to_string()]
    );
    assert_eq!(st2.active_subscriptions, 1);
    assert_eq!(st2.active_interceptors, 1);

    let res_v1: serde_json::Value = kernel
        .call_service(
            "service.caller",
            "say_hi",
            Payload::json(&json!({ "name": "Nacho" })).unwrap(),
        )
        .await
        .unwrap()
        .parse_json()
        .unwrap();
    assert_eq!(res_v1["greeter_version"], "1.0.0");
    assert_eq!(res_v1["loud_greeting"], "HELLO FROM NACHO V1, NACHO!");

    let pipe_v1: String = kernel
        .emit("demo.transform", Payload::json(&"hello").unwrap())
        .await
        .unwrap()
        .parse_json()
        .unwrap();
    assert_eq!(pipe_v1, "hello [intercepted:v1]");

    // 3. Hot-swap greeter v1 -> v2 live (zero restart, caller keeps working seamlessly!).
    kernel
        .reload_bytes("example.greeter", &greeter_v2, None)
        .await
        .unwrap();

    let res_v2: serde_json::Value = kernel
        .call_service(
            "service.caller",
            "say_hi",
            Payload::json(&json!({ "name": "Nacho" })).unwrap(),
        )
        .await
        .unwrap()
        .parse_json()
        .unwrap();
    assert_eq!(res_v2["greeter_version"], "2.0.0");
    assert_eq!(
        res_v2["loud_greeting"],
        "MEOW FROM NACHO V2 (HOT-SWAPPED!), NACHO!"
    );

    let pipe_v2: String = kernel
        .emit("demo.transform", Payload::json(&"hello").unwrap())
        .await
        .unwrap()
        .parse_json()
        .unwrap();
    assert_eq!(pipe_v2, "hello [intercepted:v2]");

    // Verify no duplicate listeners/interceptors leaked across hot-swap!
    let st_swap = kernel.status();
    assert_eq!(st_swap.active_subscriptions, 1);
    assert_eq!(st_swap.active_interceptors, 1);
    assert_eq!(st_swap.active_scopes, 2);

    // 4. Attempt hot-swap with a broken v2 component -> fails cleanly and rolls back to live v2!
    let err = kernel
        .reload_bytes("example.greeter", &greeter_broken, None)
        .await
        .unwrap_err();
    assert!(matches!(err, KernelError::Plugin { .. }));

    let res_after_rollback: serde_json::Value = kernel
        .call_service(
            "service.caller",
            "say_hi",
            Payload::json(&json!({ "name": "Nacho" })).unwrap(),
        )
        .await
        .unwrap()
        .parse_json()
        .unwrap();
    assert_eq!(res_after_rollback["greeter_version"], "2.0.0");

    // 5. Unload greeter -> caller reactively suspends back to Pending, zero leaked handles/scopes!
    kernel.unload("example.greeter").await.unwrap();
    let st_end = kernel.status();
    assert_eq!(st_end.active_services.len(), 0);
    assert_eq!(st_end.active_subscriptions, 0);
    assert_eq!(st_end.active_interceptors, 0);
    assert_eq!(st_end.active_scopes, 0);
    assert_eq!(st_end.active_handles, 0);
    assert_eq!(st_end.plugins.len(), 1);
    assert_eq!(
        st_end.plugins[0].state,
        PluginState::Pending {
            missing: vec!["service.greeter".into()]
        }
    );
}
