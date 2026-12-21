use std::process::Command;

use serde_json::{Value, json};

const PYTHON: &str = r#"
import importlib.util
import json
import os
import sys

sys.dont_write_bytecode = True

spec = importlib.util.spec_from_file_location("git_access", sys.argv[1])
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)


def run(args, skip_intent=False):
    captured = []
    module.os.execv = lambda exe, argv: captured.append([exe, argv])
    os.environ["NACHO_GIT_COAUTHOR_TRAILER"] = "Co-authored-by: Test <test@example.com>"
    if skip_intent:
        os.environ["NACHO_GIT_SKIP_INTENT"] = "1"
    else:
        os.environ.pop("NACHO_GIT_SKIP_INTENT", None)
    module.commit_command(args)
    return captured[0][1]


print(
    json.dumps(
        {
            "basic": run(["commit", "-m", "hello"]),
            "pathspec": run(["commit", "-m", "hello", "--", "file.txt"]),
            "dash_message": run(["commit", "-m", "--"]),
            "help_long": run(["commit", "--help"]),
            "help_short": run(["commit", "-h"]),
            "message_help": run(["commit", "-m", "--help"]),
            "skip_intent": run(["commit", "-m", "hello"], True),
            "global_dir": run(["-C", "/tmp/repo", "commit", "-m", "hello"]),
        }
    )
)
"#;

#[test]
fn commit_command_handles_help_message_and_pathspec() -> Result<(), Box<dyn std::error::Error>> {
    let Ok(version) = Command::new("python3").arg("--version").output() else {
        return Ok(());
    };
    if !version.status.success() {
        return Ok(());
    }
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/sandbox/git_access.py");
    let output = Command::new("python3")
        .args(["-c", PYTHON, script])
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&output.stdout)?;
    let trailer = "Co-authored-by: Test <test@example.com>";
    assert_eq!(
        value["basic"],
        json!(["git", "commit", "--trailer", trailer, "-m", "hello"])
    );
    assert_eq!(
        value["pathspec"],
        json!(["git", "commit", "--trailer", trailer, "-m", "hello", "--", "file.txt"])
    );
    assert_eq!(
        value["dash_message"],
        json!(["git", "commit", "--trailer", trailer, "-m", "--"])
    );
    assert_eq!(value["help_long"], json!(["git", "commit", "--help"]));
    assert_eq!(value["help_short"], json!(["git", "commit", "-h"]));
    assert_eq!(
        value["message_help"],
        json!(["git", "commit", "--trailer", trailer, "-m", "--help"])
    );
    assert_eq!(
        value["skip_intent"],
        json!(["git", "commit", "-m", "hello"])
    );
    assert_eq!(
        value["global_dir"],
        json!(["git", "-C", "/tmp/repo", "commit", "--trailer", trailer, "-m", "hello"])
    );
    Ok(())
}
