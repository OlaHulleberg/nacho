use std::collections::BTreeMap;
use std::sync::Mutex;

use super::{ShellRequest, ShellRunOutcome, execute};

struct LazyRunner {
    all: BTreeMap<String, String>,
    keys: Vec<String>,
    sizes: BTreeMap<String, usize>,
    requests: Mutex<Vec<Vec<String>>>,
}

impl LazyRunner {
    fn new(files: BTreeMap<String, String>) -> Self {
        let sizes = files
            .iter()
            .map(|(path, content)| (path.clone(), content.len()))
            .collect();
        Self {
            keys: files.keys().cloned().collect(),
            sizes,
            all: files,
            requests: Mutex::new(Vec::new()),
        }
    }

    fn run(&self, command: &str) -> ShellRunOutcome {
        let mut loaded = BTreeMap::new();
        for _ in 0..8 {
            let result = execute(ShellRequest {
                command: command.to_owned(),
                cwd: String::new(),
                env: BTreeMap::new(),
                keys: self.keys.clone(),
                sizes: self.sizes.clone(),
                files: loaded.clone(),
                abort_on_missing: true,
                network_cache: Vec::new(),
            });
            if let Some(outcome) = result.outcome {
                return outcome;
            }
            if !result.missing_files.is_empty() {
                self.requests
                    .lock()
                    .unwrap()
                    .push(result.missing_files.clone());
                for path in result.missing_files {
                    if let Some(content) = self.all.get(&path) {
                        loaded.insert(path, content.clone());
                    }
                }
            }
        }
        panic!("lazy shell did not converge");
    }
}

#[test]
fn lazy_shell_tracks_edits_to_unloaded_files() {
    let files = BTreeMap::from([
        ("README.md".to_owned(), "hello".to_owned()),
        ("old.txt".to_owned(), "bye".to_owned()),
    ]);
    let runner = LazyRunner::new(files);
    let outcome = runner.run("cp README.md copy.md && rm old.txt && ls");
    assert_eq!(outcome.result.exit_code, 0);
    assert_eq!(
        outcome
            .result
            .file_changes
            .get("copy.md")
            .map(String::as_str),
        Some("hello")
    );
    assert_eq!(outcome.result.deleted_files, vec!["old.txt".to_owned()]);
    assert!(outcome.result.stdout.contains("README.md"));
    assert!(!outcome.result.stdout.contains("old.txt"));
    let requested = runner.requests.lock().unwrap().clone();
    assert_eq!(requested, vec![vec!["README.md".to_owned()]]);
}

#[test]
fn host_redirect_requires_real_filesystem() {
    assert!(super::command_needs_container("echo saved > /persist/result").is_some());
    assert!(super::command_needs_container("cat /custom/mount/file").is_some());
    for option in ["-o /tmp/out", "--output=/etc/out", "-O --output-dir /tmp"] {
        assert!(
            super::command_needs_container(&format!("curl {option} https://example.org")).is_some()
        );
    }
    assert!(super::command_needs_container("curl -o /workspace/out https://example.org").is_none());
    assert!(super::command_needs_container("echo saved > /workspace/result").is_none());
}

#[test]
fn expanded_host_operands_are_not_pattern_text() {
    let runner = LazyRunner::new(BTreeMap::new());
    for cmd in [
        "sed -n '/start/,/end/p' f",
        "grep -rn '/api/v1' src",
        "echo /api",
        "cut -d / -f1",
        "echo /etc | xargs echo",
        "awk '/foo/' f",
    ] {
        assert_eq!(super::command_needs_container(cmd), None);
    }
    for cmd in [
        "OUT=/persist/result; echo saved > $OUT",
        "F=/etc/hosts; cat $F",
        "rg --files /etc",
        "echo /etc/hosts | xargs cat",
        "echo hosts | xargs -I{} cat /etc/{}",
        "echo x > /workspace/../persist/result",
    ] {
        assert_eq!(runner.run(cmd).missing_command.as_deref(), Some("host-fs"));
    }
}
