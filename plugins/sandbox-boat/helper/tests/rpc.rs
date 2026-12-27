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
