use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    process::{Command, Stdio},
};
const BIN: &str = env!("CARGO_BIN_EXE_nacho-workspaced");

#[test]
fn round_trip() -> std::io::Result<()> {
    let v = Command::new(BIN).arg("--version").output()?;
    assert_eq!(
        serde_json::from_slice::<Value>(&v.stdout)?["capabilities"][0],
        "workspace_v2"
    );
    let d = tempfile::tempdir()?;
    let root = d.path().join("ws");
    let call = |method: &str, q: Value| -> std::io::Result<Value> {
        let mut p = Command::new(BIN)
            .arg("--workspace")
            .arg(&root)
            .arg("--meta")
            .arg(d.path().join("meta"))
            .args(["rpc", method])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        if let Some(mut input) = p.stdin.take() {
            input.write_all(q.to_string().as_bytes())?;
        }
        let o = p.wait_with_output()?;
        assert!(o.status.success());
        Ok(serde_json::from_slice(&o.stdout)?)
    };
    assert_eq!(call("attach", json!({"epoch":1}))?["epoch"], 1);
    call("fs/write", json!({"path":"a","content":"one"}))?;
    call(
        "fs/edit",
        json!({"path":"a","old_text":"one","new_text":"two"}),
    )?;
    assert_eq!(call("fs/read", json!({"path":"a"}))?["content"], "two");
    let commit = || call("commit", json!({"reason":"exec","actor":"test"}));
    assert_eq!(commit()?["head_seq"], 1);
    assert_eq!(call("changes", json!({"seq":0}))?["commits"][0]["seq"], 1);
    let mut writer = Command::new("sh")
        .current_dir(&root)
        .args([
            "-c",
            "for i in $(seq 50); do echo x >> log; sleep .002; done",
        ])
        .spawn()?;
    for _ in 0..5 {
        commit()?;
    }
    writer.wait()?;
    fs::remove_file(root.join("a"))?;
    fs::create_dir(root.join("a"))?;
    fs::write(root.join("a/b"), "hello")?;
    commit()?;
    call("fs/write", json!({"path":"a","content":"again"}))?;
    call("recover", json!({}))?;
    assert_eq!(fs::read_to_string(root.join("a"))?, "again");
    Ok(())
}

#[test]
fn direct_rpc_recovers_stale_socket_and_non_utf8_files() -> std::io::Result<()> {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let d = tempfile::tempdir()?;
    let root = d.path().join("ws");
    let meta = d.path().join("meta");
    fs::create_dir_all(&root)?;
    fs::create_dir_all(&meta)?;
    fs::write(meta.join("owner.sock"), b"stale")?;
    fs::write(root.join(OsStr::from_bytes(b"raw\xfe.bin")), b"bytes")?;
    fs::write(root.join("clean.txt"), b"ok")?;
    let mut p = Command::new(BIN)
        .arg("--workspace")
        .arg(&root)
        .arg("--meta")
        .arg(&meta)
        .args(["rpc", "attach"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(mut input) = p.stdin.take() {
        input.write_all(json!({"epoch":1,"overlay":true}).to_string().as_bytes())?;
    }
    let out = p.wait_with_output()?;
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let info: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(info["epoch"], 1);
    assert_eq!(info["dirty_count"], 0);
    assert!(!meta.join("owner.sock").exists());
    Ok(())
}

#[test]
fn blob_batch_round_trip_and_byte_budget() -> std::io::Result<()> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let d = tempfile::tempdir()?;
    let root = d.path().join("ws");
    let meta = d.path().join("meta");
    let call = |method: &str, q: Value| -> std::io::Result<Value> {
        let mut p = Command::new(BIN)
            .arg("--workspace")
            .arg(&root)
            .arg("--meta")
            .arg(&meta)
            .args(["rpc", method])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        if let Some(mut input) = p.stdin.take() {
            input.write_all(q.to_string().as_bytes())?;
        }
        let o = p.wait_with_output()?;
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        Ok(serde_json::from_slice(&o.stdout)?)
    };
    let one = vec![b'a'; 50_000];
    let two = vec![b'b'; 50_000];
    let h1 = nacho_workspace::cas::hash(&one);
    let h2 = nacho_workspace::cas::hash(&two);
    call(
        "blob/put_batch",
        json!({"blobs": {h1.clone(): STANDARD.encode(&one), h2.clone(): STANDARD.encode(&two)}}),
    )?;
    let full = call("blob/get_batch", json!({"hashes": [h1.clone(), h2.clone()]}))?;
    assert_eq!(
        STANDARD.decode(full["blobs"][&h1].as_str().unwrap()).unwrap(),
        one
    );
    assert_eq!(
        STANDARD.decode(full["blobs"][&h2].as_str().unwrap()).unwrap(),
        two
    );
    let capped = call(
        "blob/get_batch",
        json!({"hashes": [h1.clone(), h2.clone()], "max_bytes": 65_536}),
    )?;
    assert_eq!(capped["blobs"].as_object().unwrap().len(), 1);
    assert!(capped["blobs"].get(&h1).is_some());
    Ok(())
}
