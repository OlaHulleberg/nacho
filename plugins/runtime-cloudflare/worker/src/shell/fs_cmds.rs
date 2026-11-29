use std::collections::{BTreeMap, BTreeSet};

use super::ShellState;
use super::parser::{glob_match, resolve_path};

pub fn cmd_cd(state: &mut ShellState, args: &[String]) -> (String, String, i32) {
    let target = args.first().map_or("", String::as_str);
    let resolved = resolve_path(&state.cwd, target);
    if !resolved.is_empty() && !dir_exists(&state.files, &resolved) {
        return (
            String::new(),
            format!("cd: {target}: No such file or directory"),
            1,
        );
    }
    state.cwd = resolved;
    (String::new(), String::new(), 0)
}

pub fn cmd_pwd(state: &ShellState) -> (String, String, i32) {
    let out = if state.cwd.is_empty() {
        "/workspace".to_owned()
    } else {
        format!("/workspace/{}", state.cwd)
    };
    (out, String::new(), 0)
}

pub fn dir_exists(files: &BTreeMap<String, String>, dir: &str) -> bool {
    let prefix = format!("{dir}/");
    files.keys().any(|k| k.starts_with(&prefix))
}

pub fn cmd_ls(state: &ShellState, args: &[String]) -> (String, String, i32) {
    let long = args.iter().any(|a| a.starts_with('-') && a.contains('l'));
    let recursive = args.iter().any(|a| a.starts_with('-') && a.contains('R'));
    let dir_only = args.iter().any(|a| a.starts_with('-') && a.contains('d'));
    let targets: Vec<&str> = args
        .iter()
        .filter(|a| !a.starts_with('-'))
        .map(String::as_str)
        .collect();
    if targets.is_empty() {
        return ls_single(state, &state.cwd, long, recursive, dir_only);
    }
    if targets.len() == 1 {
        let target = resolve_path(&state.cwd, targets[0]);
        return ls_single(state, &target, long, recursive, dir_only);
    }
    let mut lines = Vec::new();
    let mut errs = Vec::new();
    let mut code = 0;
    for raw in targets {
        let target = resolve_path(&state.cwd, raw);
        let (out, err, c) = ls_single(state, &target, long, recursive, dir_only);
        if !out.is_empty() {
            lines.push(out);
        }
        if !err.is_empty() {
            errs.push(err);
        }
        if c != 0 {
            code = c;
        }
    }
    (lines.join("\n"), errs.join("\n"), code)
}

fn ls_single(
    state: &ShellState,
    target: &str,
    long: bool,
    recursive: bool,
    dir_only: bool,
) -> (String, String, i32) {
    if !target.is_empty()
        && let Some(body) = state.files.get(target)
    {
        return (format_ls_entry(target, false, body.len(), long), String::new(), 0);
    }
    if dir_only {
        if target.is_empty() || dir_exists(&state.files, target) {
            let label = if target.is_empty() { "." } else { target };
            return (format_ls_entry(label, true, 0, long), String::new(), 0);
        }
        return (
            String::new(),
            format!("ls: cannot access '{target}': No such file or directory"),
            2,
        );
    }
    let prefix = if target.is_empty() {
        String::new()
    } else {
        format!("{target}/")
    };
    let entries = collect_ls_entries(&state.files, &prefix, recursive);
    if entries.is_empty() && !target.is_empty() {
        return (
            String::new(),
            format!("ls: cannot access '{target}': No such file or directory"),
            2,
        );
    }
    let lines: Vec<String> = entries
        .into_iter()
        .map(|(name, is_dir, bytes)| format_ls_entry(&name, is_dir, bytes, long))
        .collect();
    (lines.join("\n"), String::new(), 0)
}

fn format_ls_entry(name: &str, is_dir: bool, bytes: usize, long: bool) -> String {
    if long {
        let mode = if is_dir { "drwxr-xr-x" } else { "-rw-r--r--" };
        let suffix = if is_dir { "/" } else { "" };
        format!("{mode} {:>8} {name}{suffix}", bytes)
    } else if is_dir {
        format!("{name}/")
    } else {
        name.to_owned()
    }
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

pub fn cmd_find(state: &ShellState, args: &[String]) -> (String, String, i32) {
    let opts = parse_find_opts(&state.cwd, args);
    let prefix = if opts.root.is_empty() {
        String::new()
    } else {
        format!("{}/", opts.root)
    };
    let mut matches = BTreeSet::new();
    for path in state.files.keys() {
        if !prefix.is_empty() && path != &opts.root && !path.starts_with(&prefix) {
            continue;
        }
        let rel = path.strip_prefix(&prefix).unwrap_or(path);
        let depth = rel.split('/').count();
        if opts.maxdepth.is_some_and(|max| depth > max) {
            continue;
        }
        if opts.kind.as_deref() == Some("d") {
            collect_parent_dirs(path, &prefix, &opts, &mut matches);
            continue;
        }
        if matches_find_name(path, opts.name.as_deref(), opts.iname) {
            matches.insert(path.clone());
        }
    }
    let out: Vec<String> = matches.into_iter().collect();
    (out.join("\n"), String::new(), 0)
}

struct FindOpts {
    root: String,
    name: Option<String>,
    iname: bool,
    kind: Option<String>,
    maxdepth: Option<usize>,
}

fn parse_find_opts(cwd: &str, args: &[String]) -> FindOpts {
    let mut root = cwd.to_owned();
    let mut seen_root = false;
    let mut name = None;
    let mut iname = false;
    let mut kind = None;
    let mut maxdepth = None;
    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "-name" if idx + 1 < args.len() => {
                name = Some(args[idx + 1].clone());
                iname = false;
                idx += 2;
            }
            "-iname" if idx + 1 < args.len() => {
                name = Some(args[idx + 1].clone());
                iname = true;
                idx += 2;
            }
            "-type" if idx + 1 < args.len() => {
                kind = Some(args[idx + 1].clone());
                idx += 2;
            }
            "-maxdepth" if idx + 1 < args.len() => {
                maxdepth = args[idx + 1].parse().ok();
                idx += 2;
            }
            other if !other.starts_with('-') && !seen_root => {
                root = resolve_path(cwd, other);
                seen_root = true;
                idx += 1;
            }
            _ => idx += 1,
        }
    }
    FindOpts {
        root,
        name,
        iname,
        kind,
        maxdepth,
    }
}

fn matches_find_name(path: &str, pat: Option<&str>, ignore_case: bool) -> bool {
    let Some(pat) = pat else {
        return true;
    };
    let file = path.rsplit('/').next().unwrap_or(path);
    if ignore_case {
        glob_match(&pat.to_lowercase(), &file.to_lowercase())
    } else {
        glob_match(pat, file)
    }
}

fn collect_parent_dirs(
    path: &str,
    prefix: &str,
    opts: &FindOpts,
    out: &mut BTreeSet<String>,
) {
    let rel = path.strip_prefix(prefix).unwrap_or(path);
    let mut cur = prefix.trim_end_matches('/').to_owned();
    let segments: Vec<&str> = rel.split('/').collect();
    for (idx, seg) in segments.iter().take(segments.len().saturating_sub(1)).enumerate() {
        if opts.maxdepth.is_some_and(|max| idx + 1 > max) {
            break;
        }
        cur = if cur.is_empty() {
            (*seg).to_owned()
        } else {
            format!("{cur}/{seg}")
        };
        if matches_find_name(&cur, opts.name.as_deref(), opts.iname) {
            out.insert(cur.clone());
        }
    }
}

pub fn cmd_cat(state: &ShellState, args: &[String], stdin: &str) -> (String, String, i32) {
    let number = args.iter().any(|a| a == "-n");
    let paths: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
    let body = if paths.is_empty() {
        stdin.to_owned()
    } else {
        let mut chunks = Vec::new();
        for raw in paths {
            let key = resolve_path(&state.cwd, raw);
            let Some(text) = state.files.get(&key) else {
                return (
                    String::new(),
                    format!("cat: {raw}: No such file or directory"),
                    1,
                );
            };
            chunks.push(text.as_str());
        }
        chunks.join("\n")
    };
    if !number {
        return (body, String::new(), 0);
    }
    let numbered: Vec<String> = body
        .lines()
        .enumerate()
        .map(|(i, line)| format!("{:>6}\t{line}", i + 1))
        .collect();
    (numbered.join("\n"), String::new(), 0)
}

pub fn cmd_head(state: &ShellState, args: &[String], stdin: &str) -> (String, String, i32) {
    let (count, path) = parse_line_count(args, 10);
    let Ok(text) = read_input(state, path.as_deref(), stdin) else {
        return (String::new(), "head: file not found".to_owned(), 1);
    };
    let out: Vec<&str> = text.lines().take(count).collect();
    (out.join("\n"), String::new(), 0)
}

pub fn cmd_tail(state: &ShellState, args: &[String], stdin: &str) -> (String, String, i32) {
    let (count, path) = parse_line_count(args, 10);
    let Ok(text) = read_input(state, path.as_deref(), stdin) else {
        return (String::new(), "tail: file not found".to_owned(), 1);
    };
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(count);
    (lines[start..].join("\n"), String::new(), 0)
}

pub fn read_input(state: &ShellState, path: Option<&str>, stdin: &str) -> Result<String, ()> {
    let Some(raw) = path else {
        return Ok(stdin.to_owned());
    };
    state
        .files
        .get(&resolve_path(&state.cwd, raw))
        .cloned()
        .ok_or(())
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

pub fn cmd_touch(state: &mut ShellState, args: &[String]) -> (String, String, i32) {
    for path in args.iter().filter(|a| !a.starts_with('-')) {
        let key = resolve_path(&state.cwd, path);
        if !state.files.contains_key(&key) {
            state.write_file(&key, String::new());
        }
    }
    (String::new(), String::new(), 0)
}

pub fn cmd_rm(state: &mut ShellState, args: &[String]) -> (String, String, i32) {
    let force = args.iter().any(|a| a.starts_with('-') && a.contains('f'));
    let recursive = args
        .iter()
        .any(|a| a.starts_with('-') && (a.contains('r') || a.contains('R')));
    for raw in args.iter().filter(|a| !a.starts_with('-')) {
        let key = resolve_path(&state.cwd, raw);
        let removed = if recursive {
            let prefix = format!("{key}/");
            let victims: Vec<String> = state
                .files
                .keys()
                .filter(|k| *k == &key || k.starts_with(&prefix))
                .cloned()
                .collect();
            let any = !victims.is_empty();
            for victim in victims {
                let _ = state.remove_file(&victim);
            }
            any
        } else {
            state.remove_file(&key)
        };
        if !removed && !force {
            return (
                String::new(),
                format!("rm: cannot remove '{raw}': No such file or directory"),
                1,
            );
        }
    }
    (String::new(), String::new(), 0)
}

pub fn cmd_cp(state: &mut ShellState, args: &[String]) -> (String, String, i32) {
    let pos: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
    if pos.len() < 2 {
        return (String::new(), "cp: missing operand".to_owned(), 1);
    }
    let src = resolve_path(&state.cwd, pos[0]);
    let dst = resolve_path(&state.cwd, pos[1]);
    if let Some(body) = state.files.get(&src).cloned() {
        state.write_file(&dst, body);
        return (String::new(), String::new(), 0);
    }
    let prefix = format!("{src}/");
    let copies: Vec<(String, String)> = state
        .files
        .iter()
        .filter_map(|(k, v)| k.strip_prefix(&prefix).map(|r| (format!("{dst}/{r}"), v.clone())))
        .collect();
    if copies.is_empty() {
        return (String::new(), format!("cp: {}: No such file", pos[0]), 1);
    }
    for (path, body) in copies {
        state.write_file(&path, body);
    }
    (String::new(), String::new(), 0)
}

pub fn cmd_mv(state: &mut ShellState, args: &[String]) -> (String, String, i32) {
    let pos: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
    if pos.len() < 2 {
        return (String::new(), "mv: missing operand".to_owned(), 1);
    }
    let src = resolve_path(&state.cwd, pos[0]);
    let dst = resolve_path(&state.cwd, pos[1]);
    let Some(body) = state.files.get(&src).cloned() else {
        return (String::new(), format!("mv: {}: No such file", pos[0]), 1);
    };
    state.remove_file(&src);
    state.write_file(&dst, body);
    (String::new(), String::new(), 0)
}

pub fn cmd_tee(state: &mut ShellState, args: &[String], stdin: &str) -> (String, String, i32) {
    let append = args.iter().any(|a| a == "-a");
    for raw in args.iter().filter(|a| !a.starts_with('-')) {
        let key = resolve_path(&state.cwd, raw);
        let next = if append {
            let prev = state.files.get(&key).cloned().unwrap_or_default();
            if prev.is_empty() {
                stdin.to_owned()
            } else {
                format!("{prev}\n{stdin}")
            }
        } else {
            stdin.to_owned()
        };
        state.write_file(&key, next);
    }
    (stdin.to_owned(), String::new(), 0)
}

pub fn cmd_basename(args: &[String]) -> (String, String, i32) {
    let Some(raw) = args.first() else {
        return (String::new(), "basename: missing operand".to_owned(), 1);
    };
    let trimmed = raw.trim_end_matches('/');
    let base = trimmed.rsplit('/').next().unwrap_or(trimmed);
    let stripped = args
        .get(1)
        .and_then(|suffix| base.strip_suffix(suffix.as_str()))
        .unwrap_or(base);
    (stripped.to_owned(), String::new(), 0)
}

pub fn cmd_dirname(args: &[String]) -> (String, String, i32) {
    let Some(raw) = args.first() else {
        return (String::new(), "dirname: missing operand".to_owned(), 1);
    };
    let trimmed = raw.trim_end_matches('/');
    let dir = match trimmed.rsplit_once('/') {
        Some(("", _)) => "/",
        Some((parent, _)) => parent,
        None => ".",
    };
    (dir.to_owned(), String::new(), 0)
}

pub fn cmd_realpath(state: &ShellState, args: &[String]) -> (String, String, i32) {
    let Some(raw) = args.first() else {
        return (String::new(), "realpath: missing operand".to_owned(), 1);
    };
    let resolved = resolve_path(&state.cwd, raw);
    let full = if resolved.is_empty() {
        "/workspace".to_owned()
    } else {
        format!("/workspace/{resolved}")
    };
    (full, String::new(), 0)
}

pub fn cmd_stat(state: &ShellState, args: &[String]) -> (String, String, i32) {
    let Some(raw) = args.iter().find(|a| !a.starts_with('-')) else {
        return (String::new(), "stat: missing operand".to_owned(), 1);
    };
    let key = resolve_path(&state.cwd, raw);
    if let Some(body) = state.files.get(&key) {
        let lines = body.lines().count();
        return (
            format!("File: {key}\nSize: {}\nLines: {lines}", body.len()),
            String::new(),
            0,
        );
    }
    if dir_exists(&state.files, &key) {
        return (format!("File: {key}\nType: directory"), String::new(), 0);
    }
    (String::new(), format!("stat: cannot stat '{raw}': No such file"), 1)
}

pub fn cmd_test(state: &ShellState, args: &[String], bracket: bool) -> (String, String, i32) {
    let slice = if bracket && args.last().map(String::as_str) == Some("]") {
        &args[..args.len() - 1]
    } else {
        args
    };
    let ok = eval_test(state, slice);
    (String::new(), String::new(), i32::from(!ok))
}

fn eval_test(state: &ShellState, args: &[String]) -> bool {
    if args.first().map(String::as_str) == Some("!") {
        return !eval_test(state, &args[1..]);
    }
    match args {
        [] => false,
        [single] => !single.is_empty(),
        [op, val] => eval_unary_test(state, op, val),
        [left, op, right] => eval_binary_test(left, op, right),
        _ => false,
    }
}

fn eval_unary_test(state: &ShellState, op: &str, val: &str) -> bool {
    let resolved = resolve_path(&state.cwd, val);
    match op {
        "-f" | "-s" => state
            .files
            .get(&resolved)
            .is_some_and(|b| op == "-f" || !b.is_empty()),
        "-d" => resolved.is_empty() || dir_exists(&state.files, &resolved),
        "-e" => state.files.contains_key(&resolved) || dir_exists(&state.files, &resolved),
        "-z" => val.is_empty(),
        "-n" => !val.is_empty(),
        _ => false,
    }
}

fn eval_binary_test(left: &str, op: &str, right: &str) -> bool {
    match op {
        "=" | "==" => left == right,
        "!=" => left != right,
        "-eq" => left.parse::<i64>().ok() == right.parse::<i64>().ok(),
        "-ne" => left.parse::<i64>().ok() != right.parse::<i64>().ok(),
        "-gt" => compare_ints(left, right, |a, b| a > b),
        "-ge" => compare_ints(left, right, |a, b| a >= b),
        "-lt" => compare_ints(left, right, |a, b| a < b),
        "-le" => compare_ints(left, right, |a, b| a <= b),
        _ => false,
    }
}

fn compare_ints(left: &str, right: &str, pred: impl FnOnce(i64, i64) -> bool) -> bool {
    match (left.parse::<i64>(), right.parse::<i64>()) {
        (Ok(a), Ok(b)) => pred(a, b),
        _ => false,
    }
}

pub fn cmd_du(state: &ShellState, args: &[String]) -> (String, String, i32) {
    let human = args.iter().any(|a| a.starts_with('-') && a.contains('h'));
    let targets: Vec<&str> = args
        .iter()
        .filter(|a| !a.starts_with('-'))
        .map(String::as_str)
        .collect();
    let list = if targets.is_empty() { vec!["."] } else { targets };
    let mut lines = Vec::new();
    for raw in list {
        let key = resolve_path(&state.cwd, raw);
        let prefix = if key.is_empty() {
            String::new()
        } else {
            format!("{key}/")
        };
        let bytes: usize = state
            .files
            .iter()
            .filter(|(k, _)| key.is_empty() || *k == &key || k.starts_with(&prefix))
            .map(|(_, v)| v.len())
            .sum();
        let size = if human {
            format_human_bytes(bytes)
        } else {
            bytes.div_ceil(1024).to_string()
        };
        lines.push(format!("{size}\t{raw}"));
    }
    (lines.join("\n"), String::new(), 0)
}

fn format_human_bytes(bytes: usize) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1}M", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1}K", bytes as f64 / 1024.0)
    } else {
        format!("{bytes}B")
    }
}
