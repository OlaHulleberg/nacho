use std::collections::BTreeMap;
use std::sync::Mutex;

use nacho_contracts::exec::{ExecBackendHint, ExecRequest};

use super::{ShellRequest, ShellRunOutcome, command_needs_container, execute};

fn req(code: &str, files: Vec<(&str, &str)>) -> ExecRequest {
    ExecRequest {
        session_id: "s1".to_owned(),
        code: code.to_owned(),
        language: "shell".to_owned(),
        workspace_files: files
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect(),
        workspace_deferred: false,
        backend: ExecBackendHint::Auto,
        compute_tier: None,
        timeout_ms: 15_000,
        hydration: None,
        logical_session_id: None,
        invocation: None,
        git_handle: None,
    }
}

fn request_from_exec(request: &ExecRequest, files: BTreeMap<String, String>) -> ShellRequest {
    let _ = request;
    let sizes = files
        .iter()
        .map(|(path, content)| (path.clone(), content.len()))
        .collect();
    ShellRequest {
        command: request.code.clone(),
        cwd: String::new(),
        env: BTreeMap::new(),
        keys: files.keys().cloned().collect(),
        sizes,
        files,
        abort_on_missing: true,
        network_cache: Vec::new(),
    }
}

fn run_stateful(request: &ExecRequest) -> ShellRunOutcome {
    let result = execute(request_from_exec(request, request.workspace_files.clone()));
    result.outcome.expect("shell should complete")
}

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

    fn run(&self, request: &ExecRequest) -> ShellRunOutcome {
        let mut loaded = BTreeMap::new();
        for _ in 0..8 {
            let result = execute(ShellRequest {
                command: request.code.clone(),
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
fn supports_globs_cd_and_env_vars() {
    let request = req(
        "export GREET=hello && cd src && ls *.rs && printf '%s:%s' $GREET $(pwd) && pwd",
        vec![
            ("src/main.rs", "fn main() {}"),
            ("src/lib.rs", "pub fn ok() {}"),
            ("README.md", "hi"),
        ],
    );
    let outcome = run_stateful(&request);
    assert_eq!(outcome.result.exit_code, 0);
    assert_eq!(outcome.cwd, "src");
    assert_eq!(outcome.env.get("GREET").map(String::as_str), Some("hello"));
    assert!(outcome.result.stdout.contains("lib.rs"));
    assert!(outcome.result.stdout.contains("main.rs"));
    assert!(outcome.result.stdout.contains("/workspace/src"));
    assert!(outcome.missing_command.is_none());
}

#[test]
fn supports_dir_glob_and_ls_d() {
    let request = req(
        "ls -d */",
        vec![
            ("crates/a/Cargo.toml", ""),
            ("plugins/b/Cargo.toml", ""),
            (".gitignore", "target/"),
        ],
    );
    let outcome = run_stateful(&request);
    assert_eq!(outcome.result.exit_code, 0);
    assert_eq!(outcome.result.stdout, "crates/\nplugins/");
}

#[test]
fn supports_sed_awk_jq_sort_uniq_cut_tr_diff_xargs_and_test() {
    let files = vec![
        (
            "data.json",
            r#"{"items":[{"name":"b"},{"name":"a"},{"name":"a"}]}"#,
        ),
        ("a.txt", "one\ntwo\nthree"),
        ("b.txt", "one\nTWO\nthree"),
    ];
    let jq_out = run_stateful(&req(
        "jq -r '.items[].name' data.json | sort | uniq -c",
        files.clone(),
    ));
    assert_eq!(jq_out.result.exit_code, 0);
    assert!(jq_out.result.stdout.contains("2 a"));
    assert!(jq_out.result.stdout.contains("1 b"));

    let sed_awk = run_stateful(&req(
        "sed 's/two/2/g' a.txt | awk '{print NR,$1}' | cut -d' ' -f2 | tr 'a-z' 'A-Z'",
        files.clone(),
    ));
    assert_eq!(sed_awk.result.exit_code, 0);
    assert_eq!(sed_awk.result.stdout, "ONE\n2\nTHREE");

    let diff_out = run_stateful(&req("diff -u a.txt b.txt", files.clone()));
    assert_eq!(diff_out.result.exit_code, 1);
    assert!(diff_out.result.stdout.contains("-two"));
    assert!(diff_out.result.stdout.contains("+TWO"));

    let test_out = run_stateful(&req(
        "[ -f a.txt ] && basename src/a.rs .rs && dirname src/a.rs && realpath a.txt",
        files.clone(),
    ));
    assert_eq!(test_out.result.exit_code, 0);
    assert_eq!(test_out.result.stdout, "a\nsrc\n/workspace/a.txt");

    let xargs_out = run_stateful(&req("printf 'a.txt\\nb.txt' | xargs -I{} wc -l {}", files));
    assert_eq!(xargs_out.result.exit_code, 0);
    assert_eq!(xargs_out.result.stdout, "3\n3");
}

#[test]
fn supports_ls_find_grep_rg_and_rg_files() {
    let files = vec![
        ("README.md", "hello world\nalpha"),
        ("src/lib.rs", "pub fn alpha() {}\nlet beta = 1;"),
        ("src/main.rs", "fn main() { let beta = 2; }"),
    ];
    let listing = run_stateful(&req("rg --files", files.clone()));
    assert_eq!(listing.result.exit_code, 0);
    assert_eq!(listing.result.stdout, "README.md\nsrc/lib.rs\nsrc/main.rs");

    let filtered = run_stateful(&req("rg --files -g '*.rs'", files.clone()));
    assert_eq!(filtered.result.exit_code, 0);
    assert_eq!(filtered.result.stdout, "src/lib.rs\nsrc/main.rs");

    let grep = run_stateful(&req("grep -rn alpha src README.md", files.clone()));
    assert_eq!(grep.result.exit_code, 0);
    assert!(grep.result.stdout.contains("README.md:2:alpha"));
    assert!(grep.result.stdout.contains("src/lib.rs:1:pub fn alpha"));

    let rg = run_stateful(&req("rg -n -i BETA src", files));
    assert_eq!(rg.result.exit_code, 0);
    assert_eq!(rg.result.stdout.matches("beta").count(), 2);
    assert_eq!(command_needs_container("rg --files -g '*.rs'"), None);
    assert_eq!(command_needs_container("grep -rn alpha src"), None);
}

#[test]
fn detects_container_escalation_for_cargo_bash_and_host_paths() {
    assert_eq!(
        command_needs_container("cd crates && cargo test --workspace"),
        Some("cargo".to_owned())
    );
    assert_eq!(
        command_needs_container("cat <<'EOF' > a.rs\nfn main(){}\nEOF"),
        Some("heredoc".to_owned())
    );
    assert_eq!(
        command_needs_container("echo $(uname -a)"),
        Some("command-sub".to_owned())
    );
    assert_eq!(
        command_needs_container("cd /tmp && ls"),
        Some("host-fs".to_owned())
    );
    assert_eq!(
        command_needs_container("cat /etc/os-release"),
        Some("host-fs".to_owned())
    );
    assert_eq!(
        command_needs_container("echo hi > /tmp/out.txt"),
        Some("host-fs".to_owned())
    );
    assert_eq!(
        command_needs_container("cat < /tmp/in.txt"),
        Some("host-fs".to_owned())
    );
    assert_eq!(command_needs_container("echo hi > out.txt"), None);
    assert_eq!(
        command_needs_container("find src -name '*.rs' | sort | wc -l"),
        None
    );
    assert_eq!(command_needs_container("ls -d */ 2>/dev/null | head"), None);
    assert_eq!(
        command_needs_container(
            "curl -sS -o /dev/null -w 'status=%{http_code}\\n' https://example.com; getent hosts google.com || nslookup google.com"
        ),
        None
    );
    let outcome = run_stateful(&req("timeout 120 cargo test | tail -25", vec![]));
    assert!(outcome.missing_command.is_some());
    assert_eq!(outcome.result.exit_code, 127);
    assert_eq!(outcome.missing_command.as_deref(), Some("timeout"));
}

#[test]
fn handles_stderr_redirection() {
    let merged = run_stateful(&req("cat missing.txt 2>&1", vec![]));
    assert!(merged.result.stdout.contains("No such file"));
    assert!(merged.result.stderr.is_empty());

    let silenced = run_stateful(&req("cat missing.txt 2>/dev/null", vec![]));
    assert!(silenced.result.stderr.is_empty());
}

#[test]
fn parses_curl_flags_and_dns_targets() {
    let args: Vec<String> = [
        "-sSI",
        "-o",
        "/dev/null",
        "-w",
        "status=%{http_code}\\n",
        "https://example.com",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    let spec = super::net::parse_curl_args(&args).expect("curl spec");
    assert_eq!(spec.url, "https://example.com");
    assert_eq!(spec.method, "HEAD");
    assert!(spec.flags.head_only);
    assert_eq!(spec.output_path.as_deref(), Some("/dev/null"));
    assert_eq!(
        super::net::format_write_out(
            "status=%{http_code}\\n",
            204,
            0,
            "https://example.com",
            42.0
        ),
        "status=204"
    );
    assert_eq!(
        super::net::extract_dns_target("getent", &["hosts".to_owned(), "google.com".to_owned()]),
        Some(("google.com".to_owned(), "A".to_owned()))
    );
    assert_eq!(
        super::net::extract_dns_target("nslookup", &["google.com".to_owned()]),
        Some(("google.com".to_owned(), "A".to_owned()))
    );
}

#[test]
fn lazy_shell_lists_keys_and_sizes_without_loading_contents() {
    let files = BTreeMap::from([
        ("README.md".to_owned(), "hello world".to_owned()),
        ("src/main.rs".to_owned(), "fn main() {}\n".to_owned()),
    ]);
    let runner = LazyRunner::new(files);
    let outcome = runner.run(&req("ls -l README.md && find src -name '*.rs'", vec![]));
    assert_eq!(outcome.result.exit_code, 0);
    assert!(outcome.result.stdout.contains("README.md"));
    assert!(outcome.result.stdout.contains("src/main.rs"));
    assert!(runner.requests.lock().unwrap().is_empty());
}

#[test]
fn lazy_shell_loads_only_files_needed_by_commands() {
    let files = BTreeMap::from([
        ("README.md".to_owned(), "hello world".to_owned()),
        ("notes.txt".to_owned(), "needle\n".to_owned()),
        ("src/main.rs".to_owned(), "fn main() {}\n".to_owned()),
    ]);
    let runner = LazyRunner::new(files);
    let outcome = runner.run(&req("grep needle notes.txt | head -1", vec![]));
    assert_eq!(outcome.result.exit_code, 0);
    assert_eq!(outcome.result.stdout, "notes.txt:1:needle");
    let requested = runner.requests.lock().unwrap().clone();
    assert_eq!(requested, vec![vec!["notes.txt".to_owned()]]);
}

#[test]
fn lazy_shell_tracks_edits_to_unloaded_files() {
    let files = BTreeMap::from([
        ("README.md".to_owned(), "hello".to_owned()),
        ("old.txt".to_owned(), "bye".to_owned()),
    ]);
    let runner = LazyRunner::new(files);
    let outcome = runner.run(&req("cp README.md copy.md && rm old.txt && ls", vec![]));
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
