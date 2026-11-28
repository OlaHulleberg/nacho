use std::collections::{BTreeMap, BTreeSet};

use nacho_contracts::exec::{ExecRequest, ExecResult};
use wasm_bindgen::JsValue;
use worker::{Fetch, Headers, Method, Request, RequestInit};

const SHELL_BACKEND: &str = "cf-shell";

struct ShellState {
    files: BTreeMap<String, String>,
    changed: BTreeMap<String, String>,
    deleted: BTreeSet<String>,
    stdout: Vec<String>,
    stderr: Vec<String>,
    exit_code: i32,
}

impl ShellState {
    fn new(files: &BTreeMap<String, String>) -> Self {
        Self {
            files: files.clone(),
            changed: BTreeMap::new(),
            deleted: BTreeSet::new(),
            stdout: Vec::new(),
            stderr: Vec::new(),
            exit_code: 0,
        }
    }

    fn write_file(&mut self, path: &str, content: String) {
        let key = clean_path(path);
        if key.is_empty() {
            return;
        }
        self.deleted.remove(&key);
        self.files.insert(key.clone(), content.clone());
        self.changed.insert(key, content);
    }

    fn remove_file(&mut self, path: &str) -> bool {
        let key = clean_path(path);
        if self.files.remove(&key).is_some() {
            self.changed.remove(&key);
            self.deleted.insert(key);
            true
        } else {
            false
        }
    }

    fn finish(self) -> ExecResult {
        ExecResult {
            stdout: self.stdout.join("\n"),
            stderr: self.stderr.join("\n"),
            exit_code: self.exit_code,
            file_changes: self.changed,
            deleted_files: self.deleted.into_iter().collect(),
            backend_used: SHELL_BACKEND.to_owned(),
        }
    }
}

pub async fn run(req: &ExecRequest) -> ExecResult {
    let mut state = ShellState::new(&req.workspace_files);
    for (op, segment) in split_chains(&req.code) {
        let should_run = match op {
            ChainOp::Always => true,
            ChainOp::And => state.exit_code == 0,
            ChainOp::Or => state.exit_code != 0,
        };
        if should_run {
            run_pipeline(&mut state, &segment).await;
        }
    }
    state.finish()
}

#[derive(Clone, Copy)]
enum ChainOp {
    Always,
    And,
    Or,
}

fn split_chains(input: &str) -> Vec<(ChainOp, String)> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut next_op = ChainOp::Always;
    let mut chars = input.chars().peekable();
    let mut quote: Option<char> = None;
    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
            current.push(ch);
            continue;
        }
        if matches!(ch, '\'' | '"') {
            quote = Some(ch);
            current.push(ch);
        } else if ch == ';' || ch == '\n' {
            push_chain(&mut out, &mut current, next_op);
            next_op = ChainOp::Always;
        } else if ch == '&' && chars.peek() == Some(&'&') {
            let _ = chars.next();
            push_chain(&mut out, &mut current, next_op);
            next_op = ChainOp::And;
        } else if ch == '|' && chars.peek() == Some(&'|') {
            let _ = chars.next();
            push_chain(&mut out, &mut current, next_op);
            next_op = ChainOp::Or;
        } else {
            current.push(ch);
        }
    }
    push_chain(&mut out, &mut current, next_op);
    out
}

fn push_chain(out: &mut Vec<(ChainOp, String)>, current: &mut String, op: ChainOp) {
    let trimmed = current.trim();
    if !trimmed.is_empty() {
        out.push((op, trimmed.to_owned()));
    }
    current.clear();
}

fn split_pipes(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    for ch in input.chars() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
            current.push(ch);
        } else if matches!(ch, '\'' | '"') {
            quote = Some(ch);
            current.push(ch);
        } else if ch == '|' {
            out.push(current.trim().to_owned());
            current.clear();
        } else {
            current.push(ch);
        }
    }
    if !current.trim().is_empty() {
        out.push(current.trim().to_owned());
    }
    out
}

async fn run_pipeline(state: &mut ShellState, pipeline: &str) {
    let stages = split_pipes(pipeline);
    let mut stdin = String::new();
    for (idx, stage) in stages.iter().enumerate() {
        let (tokens, redirect) = parse_stage(stage);
        if tokens.is_empty() {
            continue;
        }
        let (out, err, code) = execute_command(state, &tokens[0], &tokens[1..], &stdin).await;
        state.exit_code = code;
        if !err.is_empty() {
            state.stderr.push(err);
        }
        if let Some((target, append)) = redirect {
            let next = if append {
                let prev = state.files.get(&clean_path(&target)).cloned().unwrap_or_default();
                if prev.is_empty() { out } else { format!("{prev}\n{out}") }
            } else {
                out
            };
            state.write_file(&target, next);
            stdin.clear();
        } else if idx + 1 < stages.len() {
            stdin = out;
        } else if !out.is_empty() {
            state.stdout.push(out);
        }
    }
}

fn parse_stage(stage: &str) -> (Vec<String>, Option<(String, bool)>) {
    let tokens = tokenize(stage);
    let mut cmd = Vec::new();
    let mut redirect = None;
    let mut iter = tokens.into_iter();
    while let Some(tok) = iter.next() {
        if tok == ">" || tok == ">>" {
            if let Some(path) = iter.next() {
                redirect = Some((path, tok == ">>"));
            }
        } else {
            cmd.push(tok);
        }
    }
    (cmd, redirect)
}

fn tokenize(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else {
                cur.push(ch);
            }
        } else if matches!(ch, '\'' | '"') {
            quote = Some(ch);
        } else if ch.is_whitespace() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else if ch == '>' {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            if chars.peek() == Some(&'>') {
                let _ = chars.next();
                out.push(">>".to_owned());
            } else {
                out.push(">".to_owned());
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

async fn execute_command(
    state: &mut ShellState,
    cmd: &str,
    args: &[String],
    stdin: &str,
) -> (String, String, i32) {
    match cmd {
        "pwd" => ("/workspace".to_owned(), String::new(), 0),
        "whoami" => ("nacho-cf".to_owned(), String::new(), 0),
        "uname" => ("Cloudflare-Workers-Sandbox".to_owned(), String::new(), 0),
        "true" => (String::new(), String::new(), 0),
        "false" => (String::new(), String::new(), 1),
        "echo" => cmd_echo(args),
        "ls" => cmd_ls(&state.files, args),
        "find" => cmd_find(&state.files, args),
        "cat" => cmd_cat(&state.files, args, stdin),
        "head" => cmd_head(&state.files, args, stdin),
        "tail" => cmd_tail(&state.files, args, stdin),
        "wc" => cmd_wc(&state.files, args, stdin),
        "grep" => cmd_grep(&state.files, args, stdin),
        "touch" => cmd_touch(state, args),
        "rm" => cmd_rm(state, args),
        "cp" => cmd_cp(state, args),
        "mv" => cmd_mv(state, args),
        "mkdir" => (String::new(), String::new(), 0),
        "curl" => cmd_curl(args).await,
        other => (
            String::new(),
            format!("cf-shell: {other}: command not available in Cloudflare isolate sandbox (available: ls, pwd, cat, head, tail, wc, grep, find, echo, touch, rm, cp, mv, mkdir, curl; or use code_exec with JavaScript)"),
            127,
        ),
    }
}

struct CurlSpec {
    url: String,
    method: Method,
    headers: Vec<(String, String)>,
    body: Option<String>,
    include_headers: bool,
    head_only: bool,
}

fn parse_curl_args(args: &[String]) -> Result<CurlSpec, String> {
    let mut url = None;
    let mut method = Method::Get;
    let mut headers = Vec::new();
    let mut body = None;
    let mut include_headers = false;
    let mut head_only = false;
    let mut idx = 0;
    while idx < args.len() {
        let arg = args[idx].as_str();
        match arg {
            "-X" | "--request" => {
                idx += 1;
                if let Some(m) = args.get(idx) {
                    method = parse_http_method(m);
                }
            }
            "-H" | "--header" => {
                idx += 1;
                if let Some(h) = args.get(idx)
                    && let Some((k, v)) = h.split_once(':')
                {
                    headers.push((k.trim().to_owned(), v.trim().to_owned()));
                }
            }
            "-d" | "--data" | "--data-raw" => {
                idx += 1;
                if let Some(d) = args.get(idx) {
                    body = Some(d.clone());
                    if matches!(method, Method::Get) {
                        method = Method::Post;
                    }
                }
            }
            "-i" | "--include" => include_headers = true,
            "-I" | "--head" => {
                head_only = true;
                method = Method::Head;
            }
            "-s" | "-S" | "-sS" | "-L" | "-f" | "-sSL" | "-fsSL" | "-sL" => {}
            other if other.starts_with('-') => {}
            other => url = Some(other.to_owned()),
        }
        idx += 1;
    }
    let Some(url) = url else {
        return Err("curl: missing URL".to_owned());
    };
    Ok(CurlSpec {
        url,
        method,
        headers,
        body,
        include_headers,
        head_only,
    })
}

fn parse_http_method(raw: &str) -> Method {
    match raw.to_ascii_uppercase().as_str() {
        "POST" => Method::Post,
        "PUT" => Method::Put,
        "PATCH" => Method::Patch,
        "DELETE" => Method::Delete,
        "HEAD" => Method::Head,
        "OPTIONS" => Method::Options,
        _ => Method::Get,
    }
}

async fn cmd_curl(args: &[String]) -> (String, String, i32) {
    let spec = match parse_curl_args(args) {
        Ok(spec) => spec,
        Err(err) => return (String::new(), err, 2),
    };
    let headers = Headers::new();
    let _ = headers.set("user-agent", "nacho-cf-curl/1.0");
    for (key, value) in &spec.headers {
        let _ = headers.set(key, value);
    }
    let mut init = RequestInit::new();
    init.with_method(spec.method);
    init.with_headers(headers);
    if let Some(body) = spec.body {
        init.with_body(Some(JsValue::from_str(&body)));
    }
    let request = match Request::new_with_init(&spec.url, &init) {
        Ok(req) => req,
        Err(err) => return (String::new(), format!("curl: {err}"), 3),
    };
    let mut response = match Fetch::Request(request).send().await {
        Ok(resp) => resp,
        Err(err) => return (String::new(), format!("curl: {err}"), 7),
    };
    let mut output = String::new();
    if spec.include_headers || spec.head_only {
        output.push_str(&format!("HTTP {}\n", response.status_code()));
        for (k, v) in response.headers().entries() {
            output.push_str(&format!("{k}: {v}\n"));
        }
        output.push('\n');
    }
    if !spec.head_only {
        match response.text().await {
            Ok(text) => output.push_str(&text),
            Err(err) => return (output, format!("curl: {err}"), 18),
        }
    }
    (output, String::new(), 0)
}

fn cmd_echo(args: &[String]) -> (String, String, i32) {
    let slice = if args.first().map(String::as_str) == Some("-n") {
        &args[1..]
    } else {
        args
    };
    (slice.join(" "), String::new(), 0)
}

fn cmd_ls(files: &BTreeMap<String, String>, args: &[String]) -> (String, String, i32) {
    let long = args
        .iter()
        .any(|a| a.starts_with('-') && a.contains('l'));
    let recursive = args
        .iter()
        .any(|a| a.starts_with('-') && a.contains('R'));
    let target = args
        .iter()
        .find(|a| !a.starts_with('-'))
        .map(|s| clean_path(s))
        .unwrap_or_default();
    if !target.is_empty()
        && let Some(body) = files.get(&target)
    {
        let line = if long {
            format!("-rw-r--r-- {:>8} {target}", body.len())
        } else {
            target
        };
        return (line, String::new(), 0);
    }
    let prefix = if target.is_empty() {
        String::new()
    } else {
        format!("{target}/")
    };
    let entries = collect_ls_entries(files, &prefix, recursive);
    if entries.is_empty() && !target.is_empty() {
        return (
            String::new(),
            format!("ls: cannot access '{target}': No such file or directory"),
            2,
        );
    }
    let lines: Vec<String> = entries
        .into_iter()
        .map(|(name, is_dir, bytes)| {
            if long {
                let mode = if is_dir { "drwxr-xr-x" } else { "-rw-r--r--" };
                let suffix = if is_dir { "/" } else { "" };
                format!("{mode} {:>8} {name}{suffix}", bytes)
            } else if is_dir {
                format!("{name}/")
            } else {
                name
            }
        })
        .collect();
    (lines.join("\n"), String::new(), 0)
}

fn collect_ls_entries(
    files: &BTreeMap<String, String>,
    prefix: &str,
    recursive: bool,
) -> Vec<(String, bool, usize)> {
    let mut dirs = BTreeSet::new();
    let mut out = Vec::new();
    for (path, body) in files {
        let Some(rest) = path.strip_prefix(prefix) else {
            continue;
        };
        if recursive {
            out.push((rest.to_owned(), false, body.len()));
            continue;
        }
        match rest.split_once('/') {
            Some((dir, _)) => {
                dirs.insert(dir.to_owned());
            }
            None => out.push((rest.to_owned(), false, body.len())),
        }
    }
    let mut combined: Vec<(String, bool, usize)> =
        dirs.into_iter().map(|d| (d, true, 0)).collect();
    combined.extend(out);
    combined.sort_by(|a, b| a.0.cmp(&b.0));
    combined
}

fn cmd_find(files: &BTreeMap<String, String>, args: &[String]) -> (String, String, i32) {
    let mut root = String::new();
    let mut needle: Option<String> = None;
    let mut idx = 0;
    while idx < args.len() {
        if (args[idx] == "-name" || args[idx] == "-iname") && idx + 1 < args.len() {
            needle = Some(args[idx + 1].trim_matches('*').to_lowercase());
            idx += 2;
        } else if !args[idx].starts_with('-') && root.is_empty() {
            root = clean_path(&args[idx]);
            idx += 1;
        } else {
            idx += 1;
        }
    }
    let prefix = if root.is_empty() {
        String::new()
    } else {
        format!("{root}/")
    };
    let matches: Vec<String> = files
        .keys()
        .filter(|path| prefix.is_empty() || *path == &root || path.starts_with(&prefix))
        .filter(|path| {
            needle
                .as_deref()
                .is_none_or(|n| path.to_lowercase().contains(n))
        })
        .cloned()
        .collect();
    (matches.join("\n"), String::new(), 0)
}

fn cmd_cat(
    files: &BTreeMap<String, String>,
    args: &[String],
    stdin: &str,
) -> (String, String, i32) {
    let paths: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
    if paths.is_empty() {
        return (stdin.to_owned(), String::new(), 0);
    }
    let mut chunks = Vec::new();
    for raw in paths {
        let key = clean_path(raw);
        let Some(body) = files.get(&key) else {
            return (
                String::new(),
                format!("cat: {raw}: No such file or directory"),
                1,
            );
        };
        chunks.push(body.as_str());
    }
    (chunks.join("\n"), String::new(), 0)
}

fn cmd_head(
    files: &BTreeMap<String, String>,
    args: &[String],
    stdin: &str,
) -> (String, String, i32) {
    let (count, path) = parse_line_count(args, 10);
    let Ok(text) = read_input(files, path.as_deref(), stdin) else {
        return (String::new(), "head: file not found".to_owned(), 1);
    };
    let out: Vec<&str> = text.lines().take(count).collect();
    (out.join("\n"), String::new(), 0)
}

fn cmd_tail(
    files: &BTreeMap<String, String>,
    args: &[String],
    stdin: &str,
) -> (String, String, i32) {
    let (count, path) = parse_line_count(args, 10);
    let Ok(text) = read_input(files, path.as_deref(), stdin) else {
        return (String::new(), "tail: file not found".to_owned(), 1);
    };
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(count);
    (lines[start..].join("\n"), String::new(), 0)
}

fn parse_line_count(args: &[String], default: usize) -> (usize, Option<String>) {
    let mut count = default;
    let mut path = None;
    let mut idx = 0;
    while idx < args.len() {
        if args[idx] == "-n" && idx + 1 < args.len() {
            if let Ok(parsed) = args[idx + 1].parse::<usize>() {
                count = parsed;
            }
            idx += 2;
        } else if let Some(rest) = args[idx].strip_prefix('-') {
            if let Ok(parsed) = rest.parse::<usize>() {
                count = parsed;
            }
            idx += 1;
        } else {
            path = Some(args[idx].clone());
            idx += 1;
        }
    }
    (count, path)
}

fn read_input(
    files: &BTreeMap<String, String>,
    path: Option<&str>,
    stdin: &str,
) -> Result<String, ()> {
    let Some(raw) = path else {
        return Ok(stdin.to_owned());
    };
    files.get(&clean_path(raw)).cloned().ok_or(())
}

fn cmd_wc(
    files: &BTreeMap<String, String>,
    args: &[String],
    stdin: &str,
) -> (String, String, i32) {
    let lines_only = args.iter().any(|a| a == "-l");
    let path = args.iter().find(|a| !a.starts_with('-')).map(String::as_str);
    let Ok(text) = read_input(files, path, stdin) else {
        return (String::new(), "wc: file not found".to_owned(), 1);
    };
    let lines = text.lines().count();
    if lines_only {
        return (lines.to_string(), String::new(), 0);
    }
    let words = text.split_whitespace().count();
    let bytes = text.len();
    (format!("{lines} {words} {bytes}"), String::new(), 0)
}

fn cmd_grep(
    files: &BTreeMap<String, String>,
    args: &[String],
    stdin: &str,
) -> (String, String, i32) {
    let ignore_case = args.iter().any(|a| a.starts_with('-') && a.contains('i'));
    let positional: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
    let Some(pattern) = positional.first() else {
        return (String::new(), "grep: missing pattern".to_owned(), 2);
    };
    let needle = if ignore_case {
        pattern.to_lowercase()
    } else {
        (*pattern).clone()
    };
    let mut hits = Vec::new();
    if positional.len() == 1 && !stdin.is_empty() {
        scan_text(&mut hits, None, stdin, &needle, ignore_case);
    } else {
        let prefix = positional
            .get(1)
            .map(|p| clean_path(p))
            .unwrap_or_default();
        for (path, body) in files {
            if !prefix.is_empty() && path != &prefix && !path.starts_with(&format!("{prefix}/")) {
                continue;
            }
            scan_text(&mut hits, Some(path.as_str()), body, &needle, ignore_case);
        }
    }
    let code = if hits.is_empty() { 1 } else { 0 };
    (hits.join("\n"), String::new(), code)
}

fn scan_text(
    hits: &mut Vec<String>,
    path: Option<&str>,
    body: &str,
    needle: &str,
    ignore_case: bool,
) {
    for (idx, line) in body.lines().enumerate() {
        let matched = if ignore_case {
            line.to_lowercase().contains(needle)
        } else {
            line.contains(needle)
        };
        if matched {
            let entry = match path {
                Some(file) => format!("{file}:{}:{line}", idx + 1),
                None => line.to_owned(),
            };
            hits.push(entry);
        }
    }
}

fn cmd_touch(state: &mut ShellState, args: &[String]) -> (String, String, i32) {
    for path in args.iter().filter(|a| !a.starts_with('-')) {
        let key = clean_path(path);
        if !state.files.contains_key(&key) {
            state.write_file(&key, String::new());
        }
    }
    (String::new(), String::new(), 0)
}

fn cmd_rm(state: &mut ShellState, args: &[String]) -> (String, String, i32) {
    let force = args.iter().any(|a| a.starts_with('-') && a.contains('f'));
    for path in args.iter().filter(|a| !a.starts_with('-')) {
        if !state.remove_file(path) && !force {
            return (
                String::new(),
                format!("rm: cannot remove '{path}': No such file or directory"),
                1,
            );
        }
    }
    (String::new(), String::new(), 0)
}

fn cmd_cp(state: &mut ShellState, args: &[String]) -> (String, String, i32) {
    let pos: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
    if pos.len() < 2 {
        return (String::new(), "cp: missing operand".to_owned(), 1);
    }
    let Some(body) = state.files.get(&clean_path(pos[0])).cloned() else {
        return (String::new(), format!("cp: {}: No such file", pos[0]), 1);
    };
    state.write_file(pos[1], body);
    (String::new(), String::new(), 0)
}

fn cmd_mv(state: &mut ShellState, args: &[String]) -> (String, String, i32) {
    let pos: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
    if pos.len() < 2 {
        return (String::new(), "mv: missing operand".to_owned(), 1);
    }
    let Some(body) = state.files.get(&clean_path(pos[0])).cloned() else {
        return (String::new(), format!("mv: {}: No such file", pos[0]), 1);
    };
    state.remove_file(pos[0]);
    state.write_file(pos[1], body);
    (String::new(), String::new(), 0)
}

fn clean_path(raw: &str) -> String {
    let trimmed = raw.trim().trim_start_matches("./").trim_start_matches('/');
    if trimmed == "." {
        return String::new();
    }
    trimmed.trim_end_matches('/').to_owned()
}
