mod fs_cmds;
mod jq;
mod net;
mod parser;
mod text;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;

use nacho_contracts::exec::{ExecRequest, ExecResult};

use self::parser::{ChainOp, parse_assignment, parse_stage, resolve_path, split_chains, split_pipes};

const SHELL_BACKEND: &str = "cf-shell";

pub type LoadFuture<'a> =
    Pin<Box<dyn Future<Output = Result<BTreeMap<String, String>, String>> + 'a>>;

pub trait FileLoader {
    fn load<'a>(&'a self, paths: Vec<String>) -> LoadFuture<'a>;
}

pub struct LazyWorkspace<'a> {
    pub keys: Vec<String>,
    pub sizes: BTreeMap<String, usize>,
    pub loader: &'a dyn FileLoader,
}

struct EmptyLoader;

impl FileLoader for EmptyLoader {
    fn load<'a>(&'a self, _paths: Vec<String>) -> LoadFuture<'a> {
        Box::pin(async { Ok(BTreeMap::new()) })
    }
}

pub struct ShellRunOutcome {
    pub result: ExecResult,
    pub cwd: String,
    pub env: BTreeMap<String, String>,
    pub missing_command: Option<String>,
}

pub struct ShellState {
    pub cwd: String,
    pub env: BTreeMap<String, String>,
    pub known: BTreeSet<String>,
    pub files: BTreeMap<String, String>,
    pub sizes: BTreeMap<String, usize>,
    pub changed: BTreeMap<String, String>,
    pub deleted: BTreeSet<String>,
    pub stdout: Vec<String>,
    pub stderr: Vec<String>,
    pub exit_code: i32,
    pub missing_command: Option<String>,
}

impl ShellState {
    fn new(
        files: &BTreeMap<String, String>,
        sizes: BTreeMap<String, usize>,
        cwd: String,
        env: BTreeMap<String, String>,
    ) -> Self {
        Self::with_known(
            files.keys().cloned().collect(),
            files.clone(),
            sizes,
            cwd,
            env,
        )
    }

    fn lazy(
        keys: Vec<String>,
        sizes: BTreeMap<String, usize>,
        cwd: String,
        env: BTreeMap<String, String>,
    ) -> Self {
        Self::with_known(keys.into_iter().collect(), BTreeMap::new(), sizes, cwd, env)
    }

    fn with_known(
        known: BTreeSet<String>,
        files: BTreeMap<String, String>,
        sizes: BTreeMap<String, usize>,
        cwd: String,
        mut env: BTreeMap<String, String>,
    ) -> Self {
        env.entry("HOME".to_owned())
            .or_insert_with(|| "/workspace".to_owned());
        env.entry("SHELL".to_owned())
            .or_insert_with(|| "/bin/sh".to_owned());
        Self {
            cwd,
            env,
            known,
            files,
            sizes,
            changed: BTreeMap::new(),
            deleted: BTreeSet::new(),
            stdout: Vec::new(),
            stderr: Vec::new(),
            exit_code: 0,
            missing_command: None,
        }
    }

    pub fn has_file(&self, path: &str) -> bool {
        self.known.contains(path)
    }

    pub fn file_size(&self, path: &str) -> usize {
        self.files
            .get(path)
            .map_or_else(|| self.sizes.get(path).copied().unwrap_or(0), String::len)
    }

    pub fn dir_exists(&self, dir: &str) -> bool {
        let prefix = format!("{dir}/");
        self.known.iter().any(|key| key.starts_with(&prefix))
    }

    pub fn write_file(&mut self, path: &str, content: String) {
        let key = resolve_path("", path);
        if key.is_empty() {
            return;
        }
        self.deleted.remove(&key);
        self.known.insert(key.clone());
        self.sizes.insert(key.clone(), content.len());
        self.files.insert(key.clone(), content.clone());
        self.changed.insert(key, content);
    }

    pub fn remove_file(&mut self, path: &str) -> bool {
        let key = resolve_path("", path);
        let existed = self.known.remove(&key);
        let loaded = self.files.remove(&key).is_some();
        self.sizes.remove(&key);
        if existed || loaded {
            self.changed.remove(&key);
            self.deleted.insert(key);
            true
        } else {
            false
        }
    }

    fn finish(self) -> ShellRunOutcome {
        ShellRunOutcome {
            result: ExecResult {
                stdout: self.stdout.join("\n"),
                stderr: self.stderr.join("\n"),
                exit_code: self.exit_code,
                file_changes: self.changed,
                deleted_files: self.deleted.into_iter().collect(),
                backend_used: SHELL_BACKEND.to_owned(),
                pending: None,
            },
            cwd: self.cwd,
            env: self.env,
            missing_command: self.missing_command,
        }
    }
}

pub fn command_needs_container(script: &str) -> Option<String> {
    if let Some(reason) = needs_bash_syntax(script) {
        return Some(reason.to_owned());
    }
    let env = BTreeMap::new();
    let known = BTreeSet::new();
    for (_, chain) in split_chains(script) {
        for stage in split_pipes(&chain) {
            let parsed = parse_stage(&stage, &env, 0, "", &known);
            let Some(cmd) = parsed.argv.first() else {
                continue;
            };
            if !is_builtin(cmd) {
                return Some(cmd.clone());
            }
            if parsed.argv[1..].iter().any(|arg| is_host_abs_path(arg)) {
                return Some("host-fs".to_owned());
            }
        }
    }
    None
}

fn needs_bash_syntax(script: &str) -> Option<&'static str> {
    let mut single = false;
    let mut chars = script.chars().peekable();
    while let Some(ch) = chars.next() {
        if single {
            if ch == '\'' {
                single = false;
            }
            continue;
        }
        if ch == '\'' {
            single = true;
        } else if ch == '`' || (ch == '$' && chars.peek() == Some(&'(')) {
            return Some("command-sub");
        } else if ch == '<' && chars.peek() == Some(&'<') {
            return Some("heredoc");
        } else if matches!(ch, '<' | '>') && chars.peek() == Some(&'(') {
            return Some("process-sub");
        }
    }
    None
}

fn is_host_abs_path(arg: &str) -> bool {
    if !arg.starts_with('/') {
        return false;
    }
    if arg == "/workspace" || arg.starts_with("/workspace/") || arg == "/dev/null" {
        return false;
    }
    arg == "/"
        || [
            "/tmp", "/etc", "/usr", "/proc", "/sys", "/var", "/opt", "/home", "/root", "/bin",
            "/sbin", "/lib", "/dev", "/cache",
        ]
        .iter()
        .any(|prefix| arg == *prefix || arg.starts_with(&format!("{prefix}/")))
}

pub fn is_builtin(cmd: &str) -> bool {
    matches!(
        cmd,
        "pwd"
            | "cd"
            | "whoami"
            | "uname"
            | "true"
            | "false"
            | "export"
            | "unset"
            | "env"
            | "printenv"
            | "echo"
            | "printf"
            | "ls"
            | "find"
            | "cat"
            | "head"
            | "tail"
            | "wc"
            | "grep"
            | "egrep"
            | "fgrep"
            | "rg"
            | "sed"
            | "awk"
            | "jq"
            | "sort"
            | "uniq"
            | "cut"
            | "tr"
            | "nl"
            | "tac"
            | "rev"
            | "diff"
            | "xargs"
            | "test"
            | "["
            | "seq"
            | "tee"
            | "basename"
            | "dirname"
            | "realpath"
            | "readlink"
            | "stat"
            | "du"
            | "touch"
            | "rm"
            | "rmdir"
            | "cp"
            | "mv"
            | "mkdir"
            | "curl"
            | "nslookup"
            | "dig"
            | "host"
            | "getent"
    )
}

pub async fn run_stateful(
    req: &ExecRequest,
    cwd: String,
    env: BTreeMap<String, String>,
    abort_on_missing: bool,
) -> ShellRunOutcome {
    let sizes = req
        .workspace_files
        .iter()
        .map(|(path, content)| (path.clone(), content.len()))
        .collect();
    let mut state = ShellState::new(&req.workspace_files, sizes, cwd, env);
    let loader = EmptyLoader;
    run_chains(&mut state, &req.code, abort_on_missing, &loader).await;
    state.finish()
}

pub async fn run_lazy(
    req: &ExecRequest,
    workspace: LazyWorkspace<'_>,
    cwd: String,
    env: BTreeMap<String, String>,
    abort_on_missing: bool,
) -> ShellRunOutcome {
    let mut state = ShellState::lazy(workspace.keys, workspace.sizes, cwd, env);
    run_chains(&mut state, &req.code, abort_on_missing, workspace.loader).await;
    state.finish()
}

async fn run_chains(
    state: &mut ShellState,
    code: &str,
    abort_on_missing: bool,
    loader: &dyn FileLoader,
) {
    for (op, segment) in split_chains(code) {
        let should_run = match op {
            ChainOp::Always => true,
            ChainOp::And => state.exit_code == 0,
            ChainOp::Or => state.exit_code != 0,
        };
        if should_run {
            run_pipeline(state, &segment, abort_on_missing, loader).await;
            if abort_on_missing && state.missing_command.is_some() {
                break;
            }
        }
    }
}

async fn run_pipeline(
    state: &mut ShellState,
    pipeline: &str,
    abort_on_missing: bool,
    loader: &dyn FileLoader,
) {
    let stages = split_pipes(pipeline);
    let mut stdin = String::new();
    for (idx, stage) in stages.iter().enumerate() {
        let parsed = parse_stage(stage, &state.env, state.exit_code, &state.cwd, &state.known);
        if parsed.argv.is_empty() {
            for (k, v) in parsed.assignments {
                state.env.insert(k, v);
            }
            continue;
        }
        let redirect_keys = redirect_prefetch_keys(state, &parsed.redirects);
        if let Err(message) = prefetch_paths(state, &redirect_keys, loader).await {
            state.stderr.push(message);
            state.exit_code = 1;
            return;
        }
        let stage_in = resolve_stage_stdin(state, parsed.redirects.stdin_path.as_deref(), &stdin);
        let saved_env = apply_temp_env(&mut state.env, &parsed.assignments);
        let (mut out, mut err, code) = if parsed.argv[0] == "xargs" {
            run_xargs(state, &parsed.argv[1..], &stage_in, loader).await
        } else {
            execute_command(state, &parsed.argv[0], &parsed.argv[1..], &stage_in, loader).await
        };
        restore_temp_env(&mut state.env, saved_env);
        state.exit_code = code;
        if parsed.redirects.stderr_null {
            err.clear();
        } else if parsed.redirects.stderr_to_stdout && !err.is_empty() {
            out = combine_streams(out, std::mem::take(&mut err));
        }
        if !err.is_empty() {
            state.stderr.push(err);
        }
        if abort_on_missing && state.missing_command.is_some() {
            return;
        }
        if let Some((target, append)) = parsed.redirects.stdout_path {
            write_redirect(state, &target, append, out);
            stdin.clear();
        } else if idx + 1 < stages.len() {
            stdin = out;
        } else if !out.is_empty() {
            state.stdout.push(out);
        }
    }
}

fn resolve_stage_stdin(state: &ShellState, path: Option<&str>, pipe_in: &str) -> String {
    let Some(raw) = path else {
        return pipe_in.to_owned();
    };
    state
        .files
        .get(&resolve_path(&state.cwd, raw))
        .cloned()
        .unwrap_or_default()
}

fn apply_temp_env(
    env: &mut BTreeMap<String, String>,
    assignments: &[(String, String)],
) -> Vec<(String, Option<String>)> {
    assignments
        .iter()
        .map(|(k, v)| {
            let prev = env.insert(k.clone(), v.clone());
            (k.clone(), prev)
        })
        .collect()
}

fn restore_temp_env(env: &mut BTreeMap<String, String>, saved: Vec<(String, Option<String>)>) {
    for (k, prev) in saved {
        match prev {
            Some(val) => {
                env.insert(k, val);
            }
            None => {
                env.remove(&k);
            }
        }
    }
}

fn combine_streams(out: String, err: String) -> String {
    if out.is_empty() {
        err
    } else {
        format!("{out}\n{err}")
    }
}

fn write_redirect(state: &mut ShellState, target: &str, append: bool, out: String) {
    if target == "/dev/null" {
        return;
    }
    let key = resolve_path(&state.cwd, target);
    let next = if append {
        let prev = state.files.get(&key).cloned().unwrap_or_default();
        if prev.is_empty() {
            out
        } else {
            format!("{prev}\n{out}")
        }
    } else {
        out
    };
    state.write_file(&key, next);
}

async fn run_xargs(
    state: &mut ShellState,
    args: &[String],
    stdin: &str,
    loader: &dyn FileLoader,
) -> (String, String, i32) {
    let (replace_str, cmd_start) = parse_xargs_opts(args);
    let template = if cmd_start < args.len() {
        &args[cmd_start..]
    } else {
        return (stdin.split_whitespace().collect::<Vec<_>>().join(" "), String::new(), 0);
    };
    let mut outputs = Vec::new();
    let mut errors = Vec::new();
    let mut last_code = 0;
    if let Some(marker) = replace_str {
        for line in stdin.lines().map(str::trim).filter(|l| !l.is_empty()) {
            let argv: Vec<String> = template.iter().map(|t| t.replace(&marker, line)).collect();
            let (out, err, code) = execute_command(state, &argv[0], &argv[1..], "", loader).await;
            if !out.is_empty() {
                outputs.push(out);
            }
            if !err.is_empty() {
                errors.push(err);
            }
            last_code = code;
        }
    } else {
        let mut argv = template.to_vec();
        argv.extend(stdin.split_whitespace().map(str::to_owned));
        let (out, err, code) = execute_command(state, &argv[0], &argv[1..], "", loader).await;
        if !out.is_empty() {
            outputs.push(out);
        }
        if !err.is_empty() {
            errors.push(err);
        }
        last_code = code;
    }
    (outputs.join("\n"), errors.join("\n"), last_code)
}

fn parse_xargs_opts(args: &[String]) -> (Option<String>, usize) {
    let mut replace = None;
    let mut idx = 0;
    while idx < args.len() {
        let a = args[idx].as_str();
        if a == "-I" && idx + 1 < args.len() {
            replace = Some(args[idx + 1].clone());
            idx += 2;
        } else if let Some(rest) = a.strip_prefix("-I") {
            replace = Some(rest.to_owned());
            idx += 1;
        } else if a == "-n" && idx + 1 < args.len() {
            idx += 2;
        } else if a.starts_with('-') {
            idx += 1;
        } else {
            break;
        }
    }
    (replace, idx)
}

async fn execute_command(
    state: &mut ShellState,
    cmd: &str,
    args: &[String],
    stdin: &str,
    loader: &dyn FileLoader,
) -> (String, String, i32) {
    if let Err(message) = prefetch_command(state, cmd, args, loader).await {
        return (String::new(), message, 1);
    }
    match cmd {
        "curl" => return net::cmd_curl(state, args).await,
        "nslookup" | "dig" | "host" | "getent" => return net::cmd_dns(cmd, args).await,
        _ => {}
    }
    if let Some(res) = execute_text_cmd(state, cmd, args, stdin) {
        return res;
    }
    execute_fs_or_meta_cmd(state, cmd, args, stdin)
}

fn redirect_prefetch_keys(state: &ShellState, redirects: &parser::Redirects) -> Vec<String> {
    let mut keys = Vec::new();
    if let Some(path) = redirects.stdin_path.as_deref() {
        keys.push(resolve_path(&state.cwd, path));
    }
    if let Some((path, true)) = redirects.stdout_path.as_ref() {
        keys.push(resolve_path(&state.cwd, path));
    }
    keys
}

async fn prefetch_command(
    state: &mut ShellState,
    cmd: &str,
    args: &[String],
    loader: &dyn FileLoader,
) -> Result<(), String> {
    let keys = command_file_candidates(state, cmd, args);
    prefetch_paths(state, &keys, loader).await
}

fn command_file_candidates(state: &ShellState, cmd: &str, args: &[String]) -> Vec<String> {
    let mut keys = BTreeSet::new();
    match cmd {
        "rg" if args.iter().any(|arg| arg == "--files") => {}
        "grep" | "egrep" | "fgrep" | "rg" => {
            let positional = args
                .iter()
                .filter(|arg| !arg.starts_with('-'))
                .collect::<Vec<_>>();
            if positional.len() > 1 {
                for raw in &positional[1..] {
                    add_path_or_tree(state, &resolve_path(&state.cwd, raw), &mut keys);
                }
            } else if !positional.is_empty() {
                add_path_or_tree(state, &state.cwd, &mut keys);
            }
        }
        "cat" | "head" | "tail" | "wc" | "sort" | "uniq" | "cut" | "awk" | "jq" | "sed"
        | "nl" | "tac" | "rev" | "diff" | "stat" | "cp" | "mv" => {
            for raw in args.iter().filter(|arg| !arg.starts_with('-')) {
                add_path_or_tree(state, &resolve_path(&state.cwd, raw), &mut keys);
            }
        }
        "tee" if args.iter().any(|arg| arg == "-a") => {
            for raw in args.iter().filter(|arg| !arg.starts_with('-')) {
                let key = resolve_path(&state.cwd, raw);
                if state.has_file(&key) {
                    keys.insert(key);
                }
            }
        }
        _ => {}
    }
    keys.into_iter().collect()
}

fn add_path_or_tree(state: &ShellState, key: &str, keys: &mut BTreeSet<String>) {
    if state.has_file(key) {
        keys.insert(key.to_owned());
        return;
    }
    if key.is_empty() {
        keys.extend(state.known.iter().cloned());
        return;
    }
    let prefix = format!("{key}/");
    keys.extend(
        state
            .known
            .iter()
            .filter(|path| path.starts_with(&prefix))
            .cloned(),
    );
}

async fn prefetch_paths(
    state: &mut ShellState,
    keys: &[String],
    loader: &dyn FileLoader,
) -> Result<(), String> {
    let mut missing = Vec::new();
    let mut seen = BTreeSet::new();
    for key in keys {
        if !state.known.contains(key)
            || state.files.contains_key(key)
            || !seen.insert(key.clone())
        {
            continue;
        }
        missing.push(key.clone());
    }
    if missing.is_empty() {
        return Ok(());
    }
    let mut loaded = loader.load(missing.clone()).await?;
    for key in missing {
        if let Some(content) = loaded.remove(&key) {
            state.files.insert(key, content);
        }
    }
    Ok(())
}

fn execute_text_cmd(
    state: &mut ShellState,
    cmd: &str,
    args: &[String],
    stdin: &str,
) -> Option<(String, String, i32)> {
    let res = match cmd {
        "env" | "printenv" => text::cmd_env(state, args),
        "echo" => text::cmd_echo(args),
        "printf" => text::cmd_printf(args),
        "wc" => text::cmd_wc(state, args, stdin),
        "grep" | "egrep" | "fgrep" => text::cmd_grep(state, args, stdin),
        "rg" if args.iter().any(|arg| arg == "--files") => text::cmd_rg_files(state, args),
        "rg" => text::cmd_grep(state, args, stdin),
        "sed" => text::cmd_sed(state, args, stdin),
        "awk" => text::cmd_awk(state, args, stdin),
        "jq" => {
            let cwd = state.cwd.clone();
            let files = &state.files;
            jq::cmd_jq(args, stdin, |p| files.get(&resolve_path(&cwd, p)).cloned())
        }
        "sort" => text::cmd_sort(state, args, stdin),
        "uniq" => text::cmd_uniq(state, args, stdin),
        "cut" => text::cmd_cut(state, args, stdin),
        "tr" => text::cmd_tr(args, stdin),
        "nl" => text::cmd_nl(state, args, stdin),
        "tac" => text::cmd_tac(state, args, stdin),
        "rev" => text::cmd_rev(state, args, stdin),
        "diff" => text::cmd_diff(state, args),
        "seq" => text::cmd_seq(args),
        _ => return None,
    };
    Some(res)
}

fn execute_fs_or_meta_cmd(
    state: &mut ShellState,
    cmd: &str,
    args: &[String],
    stdin: &str,
) -> (String, String, i32) {
    match cmd {
        "pwd" => fs_cmds::cmd_pwd(state),
        "cd" => fs_cmds::cmd_cd(state, args),
        "whoami" => ("nacho-cf".to_owned(), String::new(), 0),
        "uname" => ("Cloudflare-Workers-Isolate".to_owned(), String::new(), 0),
        "true" => (String::new(), String::new(), 0),
        "false" => (String::new(), String::new(), 1),
        "export" => cmd_export(state, args),
        "unset" => cmd_unset(state, args),
        "ls" => fs_cmds::cmd_ls(state, args),
        "find" => fs_cmds::cmd_find(state, args),
        "cat" => fs_cmds::cmd_cat(state, args, stdin),
        "head" => fs_cmds::cmd_head(state, args, stdin),
        "tail" => fs_cmds::cmd_tail(state, args, stdin),
        "test" => fs_cmds::cmd_test(state, args, false),
        "[" => fs_cmds::cmd_test(state, args, true),
        "tee" => fs_cmds::cmd_tee(state, args, stdin),
        "basename" => fs_cmds::cmd_basename(args),
        "dirname" => fs_cmds::cmd_dirname(args),
        "realpath" | "readlink" => fs_cmds::cmd_realpath(state, args),
        "stat" => fs_cmds::cmd_stat(state, args),
        "du" => fs_cmds::cmd_du(state, args),
        "touch" => fs_cmds::cmd_touch(state, args),
        "rm" | "rmdir" => fs_cmds::cmd_rm(state, args),
        "cp" => fs_cmds::cmd_cp(state, args),
        "mv" => fs_cmds::cmd_mv(state, args),
        "mkdir" => (String::new(), String::new(), 0),
        other => {
            state.missing_command = Some(other.to_owned());
            (
                String::new(),
                format!("cf-shell: {other}: command not available in isolate"),
                127,
            )
        }
    }
}

fn cmd_export(state: &mut ShellState, args: &[String]) -> (String, String, i32) {
    for arg in args {
        if let Some((k, v)) = parse_assignment(arg) {
            state.env.insert(k, v);
        }
    }
    (String::new(), String::new(), 0)
}

fn cmd_unset(state: &mut ShellState, args: &[String]) -> (String, String, i32) {
    for arg in args {
        state.env.remove(arg);
    }
    (String::new(), String::new(), 0)
}
