use std::collections::BTreeSet;

use super::ShellState;
use super::fs_cmds::read_input;
use super::parser::{glob_match, resolve_path};

pub fn cmd_echo(args: &[String]) -> (String, String, i32) {
    let mut no_newline = false;
    let mut escape = false;
    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "-n" => no_newline = true,
            "-e" => escape = true,
            "-ne" | "-en" => {
                no_newline = true;
                escape = true;
            }
            _ => break,
        }
        idx += 1;
    }
    let _ = no_newline;
    let joined = args[idx..].join(" ");
    let out = if escape { unescape(&joined) } else { joined };
    (out, String::new(), 0)
}

pub fn cmd_printf(args: &[String]) -> (String, String, i32) {
    let Some(fmt) = args.first() else {
        return (String::new(), "printf: missing format".to_owned(), 1);
    };
    let mut out = String::new();
    let mut arg_idx = 1;
    let mut chars = fmt.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            push_escape(&mut chars, &mut out);
        } else if ch == '%'
            && let Some(spec) = chars.next()
        {
            if spec == '%' {
                out.push('%');
            } else {
                let val = args.get(arg_idx).map_or("", String::as_str);
                arg_idx += 1;
                out.push_str(val);
            }
        } else {
            out.push(ch);
        }
    }
    (out.trim_end_matches('\n').to_owned(), String::new(), 0)
}

fn unescape(input: &str) -> String {
    let mut out = String::new();
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            push_escape(&mut chars, &mut out);
        } else {
            out.push(ch);
        }
    }
    out
}

fn push_escape(chars: &mut std::iter::Peekable<std::str::Chars<'_>>, out: &mut String) {
    match chars.next() {
        Some('n') => out.push('\n'),
        Some('t') => out.push('\t'),
        Some('r') => out.push('\r'),
        Some('\\') => out.push('\\'),
        Some(other) => {
            out.push('\\');
            out.push(other);
        }
        None => out.push('\\'),
    }
}

pub fn cmd_wc(state: &ShellState, args: &[String], stdin: &str) -> (String, String, i32) {
    let lines_only = args.iter().any(|a| a == "-l");
    let words_only = args.iter().any(|a| a == "-w");
    let bytes_only = args.iter().any(|a| a == "-c");
    let path = args
        .iter()
        .find(|a| !a.starts_with('-'))
        .map(String::as_str);
    let Ok(text) = read_input(state, path, stdin) else {
        return (String::new(), "wc: file not found".to_owned(), 1);
    };
    let lines = text.lines().count();
    let words = text.split_whitespace().count();
    let bytes = text.len();
    let out = if lines_only {
        lines.to_string()
    } else if words_only {
        words.to_string()
    } else if bytes_only {
        bytes.to_string()
    } else {
        format!("{lines} {words} {bytes}")
    };
    (out, String::new(), 0)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GrepMode {
    Lines,
    FilesOnly,
    CountOnly,
}

struct GrepOpts {
    ignore_case: bool,
    invert: bool,
    mode: GrepMode,
}

pub fn cmd_rg_files(state: &ShellState, args: &[String]) -> (String, String, i32) {
    let mut globs = Vec::new();
    let mut paths = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if (arg == "-g" || arg == "--glob") && index + 1 < args.len() {
            globs.push(args[index + 1].clone());
            index += 2;
            continue;
        }
        if let Some(pattern) = arg.strip_prefix("--glob=") {
            globs.push(pattern.to_owned());
            index += 1;
            continue;
        }
        if !arg.starts_with('-') {
            paths.push(resolve_path(&state.cwd, arg));
        }
        index += 1;
    }
    if paths.is_empty() {
        paths.push(state.cwd.clone());
    }
    let mut matches = Vec::new();
    for path in &state.known {
        let under = paths.iter().any(|target| {
            target.is_empty() || path == target || path.starts_with(&format!("{target}/"))
        });
        if !under {
            continue;
        }
        if !globs.is_empty()
            && !globs.iter().any(|pattern| {
                glob_match(pattern, path)
                    || glob_match(pattern, path.rsplit('/').next().unwrap_or(path))
            })
        {
            continue;
        }
        let display = if state.cwd.is_empty() {
            path.clone()
        } else {
            path.strip_prefix(&format!("{}/", state.cwd))
                .unwrap_or(path)
                .to_owned()
        };
        matches.push(display);
    }
    matches.sort();
    matches.dedup();
    let code = if matches.is_empty() { 1 } else { 0 };
    (matches.join("\n"), String::new(), code)
}

pub fn cmd_grep(state: &ShellState, args: &[String], stdin: &str) -> (String, String, i32) {
    let flags: String = args
        .iter()
        .filter(|a| a.starts_with('-') && a.len() > 1)
        .map(String::as_str)
        .collect();
    let mode = if flags.contains('l') {
        GrepMode::FilesOnly
    } else if flags.contains('c') {
        GrepMode::CountOnly
    } else {
        GrepMode::Lines
    };
    let opts = GrepOpts {
        ignore_case: flags.contains('i'),
        invert: flags.contains('v'),
        mode,
    };
    let positional: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
    let Some(pattern) = positional.first() else {
        return (String::new(), "grep: missing pattern".to_owned(), 2);
    };
    let needle = if opts.ignore_case {
        pattern.to_lowercase()
    } else {
        (*pattern).clone()
    };
    let mut hits = Vec::new();
    if positional.len() == 1 && !stdin.is_empty() {
        scan_text(&mut hits, None, stdin, &needle, &opts);
    } else {
        let targets: Vec<String> = if positional.len() > 1 {
            positional[1..]
                .iter()
                .map(|p| resolve_path(&state.cwd, p))
                .collect()
        } else {
            vec![state.cwd.clone()]
        };
        for (path, body) in &state.files {
            if !matches_any_target(path, &targets) {
                continue;
            }
            scan_text(&mut hits, Some(path.as_str()), body, &needle, &opts);
        }
    }
    let code = i32::from(hits.is_empty());
    (hits.join("\n"), String::new(), code)
}

fn matches_any_target(path: &str, targets: &[String]) -> bool {
    targets
        .iter()
        .any(|t| t.is_empty() || path == t || path.starts_with(&format!("{t}/")))
}

fn scan_text(
    hits: &mut Vec<String>,
    path: Option<&str>,
    body: &str,
    needle: &str,
    opts: &GrepOpts,
) {
    let mut matched_lines = Vec::new();
    for (idx, line) in body.lines().enumerate() {
        let contains = if opts.ignore_case {
            line.to_lowercase().contains(needle)
        } else {
            line.contains(needle)
        };
        if contains != opts.invert {
            matched_lines.push((idx + 1, line));
        }
    }
    if matched_lines.is_empty() {
        return;
    }
    if opts.mode == GrepMode::FilesOnly {
        if let Some(file) = path {
            hits.push(file.to_owned());
        }
        return;
    }
    if opts.mode == GrepMode::CountOnly {
        let entry = match path {
            Some(file) => format!("{file}:{}", matched_lines.len()),
            None => matched_lines.len().to_string(),
        };
        hits.push(entry);
        return;
    }
    for (num, line) in matched_lines {
        let entry = match path {
            Some(file) => format!("{file}:{num}:{line}"),
            None => line.to_owned(),
        };
        hits.push(entry);
    }
}

pub fn cmd_sort(state: &ShellState, args: &[String], stdin: &str) -> (String, String, i32) {
    let reverse = args.iter().any(|a| a.starts_with('-') && a.contains('r'));
    let numeric = args.iter().any(|a| a.starts_with('-') && a.contains('n'));
    let unique = args.iter().any(|a| a.starts_with('-') && a.contains('u'));
    let path = args
        .iter()
        .find(|a| !a.starts_with('-'))
        .map(String::as_str);
    let Ok(text) = read_input(state, path, stdin) else {
        return (String::new(), "sort: file not found".to_owned(), 1);
    };
    let mut lines: Vec<&str> = text.lines().collect();
    if numeric {
        lines.sort_by(|a, b| {
            let na = a.trim().parse::<f64>().unwrap_or(0.0);
            let nb = b.trim().parse::<f64>().unwrap_or(0.0);
            na.total_cmp(&nb)
        });
    } else {
        lines.sort_unstable();
    }
    if reverse {
        lines.reverse();
    }
    if unique {
        lines.dedup();
    }
    (lines.join("\n"), String::new(), 0)
}

pub fn cmd_uniq(state: &ShellState, args: &[String], stdin: &str) -> (String, String, i32) {
    let count = args.iter().any(|a| a.starts_with('-') && a.contains('c'));
    let dup_only = args.iter().any(|a| a.starts_with('-') && a.contains('d'));
    let path = args
        .iter()
        .find(|a| !a.starts_with('-'))
        .map(String::as_str);
    let Ok(text) = read_input(state, path, stdin) else {
        return (String::new(), "uniq: file not found".to_owned(), 1);
    };
    let mut runs: Vec<(&str, usize)> = Vec::new();
    for line in text.lines() {
        if let Some(last) = runs.last_mut()
            && last.0 == line
        {
            last.1 += 1;
        } else {
            runs.push((line, 1));
        }
    }
    let out: Vec<String> = runs
        .into_iter()
        .filter(|(_, n)| !dup_only || *n > 1)
        .map(|(line, n)| {
            if count {
                format!("{n:>7} {line}")
            } else {
                line.to_owned()
            }
        })
        .collect();
    (out.join("\n"), String::new(), 0)
}

pub fn cmd_cut(state: &ShellState, args: &[String], stdin: &str) -> (String, String, i32) {
    let (delim, fields, chars_spec, path) = parse_cut_args(args);
    let Ok(text) = read_input(state, path.as_deref(), stdin) else {
        return (String::new(), "cut: file not found".to_owned(), 1);
    };
    let out: Vec<String> = text
        .lines()
        .map(|line| apply_cut(line, delim, fields.as_deref(), chars_spec.as_deref()))
        .collect();
    (out.join("\n"), String::new(), 0)
}

fn parse_cut_args(args: &[String]) -> (char, Option<String>, Option<String>, Option<String>) {
    let mut delim = '\t';
    let mut fields = None;
    let mut chars_spec = None;
    let mut path = None;
    let mut idx = 0;
    while idx < args.len() {
        let a = args[idx].as_str();
        if a == "-d" && idx + 1 < args.len() {
            delim = args[idx + 1].chars().next().unwrap_or('\t');
            idx += 2;
        } else if let Some(rest) = a.strip_prefix("-d") {
            delim = rest.chars().next().unwrap_or('\t');
            idx += 1;
        } else if a == "-f" && idx + 1 < args.len() {
            fields = Some(args[idx + 1].clone());
            idx += 2;
        } else if let Some(rest) = a.strip_prefix("-f") {
            fields = Some(rest.to_owned());
            idx += 1;
        } else if a == "-c" && idx + 1 < args.len() {
            chars_spec = Some(args[idx + 1].clone());
            idx += 2;
        } else if let Some(rest) = a.strip_prefix("-c") {
            chars_spec = Some(rest.to_owned());
            idx += 1;
        } else if !a.starts_with('-') {
            path = Some(args[idx].clone());
            idx += 1;
        } else {
            idx += 1;
        }
    }
    (delim, fields, chars_spec, path)
}

fn apply_cut(line: &str, delim: char, fields: Option<&str>, chars_spec: Option<&str>) -> String {
    if let Some(spec) = chars_spec {
        let chars: Vec<char> = line.chars().collect();
        let idxs = parse_indices(spec, chars.len());
        return idxs
            .into_iter()
            .filter_map(|i| chars.get(i).copied())
            .collect();
    }
    if let Some(spec) = fields {
        let parts: Vec<&str> = line.split(delim).collect();
        let idxs = parse_indices(spec, parts.len());
        let picked: Vec<&str> = idxs
            .into_iter()
            .filter_map(|i| parts.get(i).copied())
            .collect();
        return picked.join(&delim.to_string());
    }
    line.to_owned()
}

fn parse_indices(spec: &str, max_len: usize) -> Vec<usize> {
    let mut out = Vec::new();
    for part in spec.split(',') {
        if let Some((start, end)) = part.split_once('-') {
            let s = start.parse::<usize>().unwrap_or(1).saturating_sub(1);
            let e = end.parse::<usize>().unwrap_or(max_len).min(max_len);
            out.extend(s..e);
        } else if let Ok(n) = part.parse::<usize>()
            && n > 0
        {
            out.push(n - 1);
        }
    }
    out
}

pub fn cmd_tr(args: &[String], stdin: &str) -> (String, String, i32) {
    let delete = args.iter().any(|a| a == "-d");
    let pos: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
    let Some(set1_raw) = pos.first() else {
        return (String::new(), "tr: missing operand".to_owned(), 1);
    };
    let set1 = expand_tr_set(set1_raw);
    if delete {
        let drop: BTreeSet<char> = set1.into_iter().collect();
        let out: String = stdin.chars().filter(|c| !drop.contains(c)).collect();
        return (out, String::new(), 0);
    }
    let set2 = pos.get(1).map(|s| expand_tr_set(s)).unwrap_or_default();
    if set2.is_empty() {
        return (stdin.to_owned(), String::new(), 0);
    }
    let out: String = stdin
        .chars()
        .map(|c| match set1.iter().position(|s| *s == c) {
            Some(idx) => set2.get(idx).or_else(|| set2.last()).copied().unwrap_or(c),
            None => c,
        })
        .collect();
    (out, String::new(), 0)
}

fn expand_tr_set(raw: &str) -> Vec<char> {
    let expanded = unescape(raw);
    let chars: Vec<char> = expanded.chars().collect();
    let mut out = Vec::new();
    let mut idx = 0;
    while idx < chars.len() {
        if idx + 2 < chars.len() && chars[idx + 1] == '-' {
            for ch in chars[idx]..=chars[idx + 2] {
                out.push(ch);
            }
            idx += 3;
        } else {
            out.push(chars[idx]);
            idx += 1;
        }
    }
    out
}

pub fn cmd_sed(state: &mut ShellState, args: &[String], stdin: &str) -> (String, String, i32) {
    let quiet = args.iter().any(|a| a == "-n");
    let inplace = args.iter().any(|a| a == "-i");
    let pos: Vec<&String> = args
        .iter()
        .filter(|a| !a.starts_with('-') || a.as_str() == "-")
        .collect();
    let Some(script) = pos.first() else {
        return (String::new(), "sed: missing script".to_owned(), 1);
    };
    let path = pos.get(1).map(|s| s.as_str());
    let Ok(text) = read_input(state, path, stdin) else {
        return (String::new(), "sed: file not found".to_owned(), 1);
    };
    let result = apply_sed(&text, script, quiet);
    if inplace && let Some(raw_path) = path {
        let key = resolve_path(&state.cwd, raw_path);
        state.write_file(&key, result);
        return (String::new(), String::new(), 0);
    }
    (result, String::new(), 0)
}

fn apply_sed(text: &str, script: &str, quiet: bool) -> String {
    if let Some(rest) = script.strip_prefix('s')
        && let Some(delim) = rest.chars().next()
    {
        let parts: Vec<&str> = rest[delim.len_utf8()..].split(delim).collect();
        if parts.len() >= 2 {
            let pat = parts[0];
            let rep = parts[1];
            let global = parts.get(2).is_some_and(|f| f.contains('g'));
            let lines: Vec<String> = text
                .lines()
                .map(|line| {
                    if global {
                        line.replace(pat, rep)
                    } else {
                        line.replacen(pat, rep, 1)
                    }
                })
                .collect();
            return lines.join("\n");
        }
    }
    if quiet && let Some(range) = script.strip_suffix('p') {
        let lines: Vec<&str> = text.lines().collect();
        return slice_sed_lines(&lines, range).join("\n");
    }
    if let Some(pat) = script.strip_prefix('/').and_then(|s| s.strip_suffix("/d")) {
        let kept: Vec<&str> = text.lines().filter(|l| !l.contains(pat)).collect();
        return kept.join("\n");
    }
    text.to_owned()
}

fn slice_sed_lines<'a>(lines: &[&'a str], range: &str) -> Vec<&'a str> {
    if let Some((start, end)) = range.split_once(',') {
        let s = start.parse::<usize>().unwrap_or(1).saturating_sub(1);
        let e = if end == "$" {
            lines.len()
        } else {
            end.parse::<usize>().unwrap_or(lines.len()).min(lines.len())
        };
        return lines.get(s..e).unwrap_or_default().to_vec();
    }
    let idx = range.parse::<usize>().unwrap_or(1).saturating_sub(1);
    lines.get(idx).copied().into_iter().collect()
}

pub fn cmd_awk(state: &ShellState, args: &[String], stdin: &str) -> (String, String, i32) {
    let (sep, prog, path) = parse_awk_args(args);
    let Some(program) = prog else {
        return (String::new(), "awk: missing program".to_owned(), 1);
    };
    let Ok(text) = read_input(state, path.as_deref(), stdin) else {
        return (String::new(), "awk: file not found".to_owned(), 1);
    };
    let (filter, body) = split_awk_program(&program);
    let mut out = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        if let Some(pat) = &filter
            && !line.contains(pat.as_str())
        {
            continue;
        }
        let fields: Vec<&str> = match &sep {
            Some(d) => line.split(d.as_str()).collect(),
            None => line.split_whitespace().collect(),
        };
        out.push(eval_awk_print(&body, line, &fields, idx + 1));
    }
    (out.join("\n"), String::new(), 0)
}

fn parse_awk_args(args: &[String]) -> (Option<String>, Option<String>, Option<String>) {
    let mut sep = None;
    let mut prog = None;
    let mut path = None;
    let mut idx = 0;
    while idx < args.len() {
        let a = args[idx].as_str();
        if a == "-F" && idx + 1 < args.len() {
            sep = Some(args[idx + 1].clone());
            idx += 2;
        } else if let Some(rest) = a.strip_prefix("-F") {
            sep = Some(rest.to_owned());
            idx += 1;
        } else if !a.starts_with('-') {
            if prog.is_none() {
                prog = Some(args[idx].clone());
            } else {
                path = Some(args[idx].clone());
            }
            idx += 1;
        } else {
            idx += 1;
        }
    }
    (sep, prog, path)
}

fn split_awk_program(program: &str) -> (Option<String>, String) {
    let trimmed = program.trim();
    if let Some(rest) = trimmed.strip_prefix('/')
        && let Some((pat, tail)) = rest.split_once('/')
    {
        return (Some(pat.to_owned()), tail.trim().to_owned());
    }
    (None, trimmed.to_owned())
}

fn eval_awk_print(body: &str, line: &str, fields: &[&str], nr: usize) -> String {
    let inner = body
        .trim()
        .trim_start_matches('{')
        .trim_end_matches('}')
        .trim();
    let expr = inner.strip_prefix("print").map_or("", str::trim);
    if expr.is_empty() || expr == "$0" {
        return line.to_owned();
    }
    let parts: Vec<String> = expr
        .split(',')
        .map(|token| eval_awk_expr(token.trim(), line, fields, nr))
        .collect();
    parts.join(" ")
}

fn eval_awk_expr(expr: &str, line: &str, fields: &[&str], nr: usize) -> String {
    if expr == "NR" {
        return nr.to_string();
    }
    if expr == "NF" {
        return fields.len().to_string();
    }
    if expr == "$NF" {
        return fields.last().copied().unwrap_or_default().to_owned();
    }
    if expr == "$0" {
        return line.to_owned();
    }
    if let Some(num) = expr.strip_prefix('$')
        && let Ok(n) = num.parse::<usize>()
        && n > 0
    {
        return fields.get(n - 1).copied().unwrap_or_default().to_owned();
    }
    expr.trim_matches('"').to_owned()
}

pub fn cmd_diff(state: &ShellState, args: &[String]) -> (String, String, i32) {
    let pos: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
    if pos.len() < 2 {
        return (String::new(), "diff: missing file operand".to_owned(), 2);
    }
    let left_key = resolve_path(&state.cwd, pos[0]);
    let right_key = resolve_path(&state.cwd, pos[1]);
    let (Some(left), Some(right)) = (state.files.get(&left_key), state.files.get(&right_key))
    else {
        return (String::new(), "diff: file not found".to_owned(), 2);
    };
    if left == right {
        return (String::new(), String::new(), 0);
    }
    let mut out = vec![format!("--- {left_key}"), format!("+++ {right_key}")];
    let l_lines: Vec<&str> = left.lines().collect();
    let r_lines: Vec<&str> = right.lines().collect();
    let max = l_lines.len().max(r_lines.len());
    for i in 0..max {
        match (l_lines.get(i), r_lines.get(i)) {
            (Some(a), Some(b)) if a == b => out.push(format!(" {a}")),
            (Some(a), Some(b)) => {
                out.push(format!("-{a}"));
                out.push(format!("+{b}"));
            }
            (Some(a), None) => out.push(format!("-{a}")),
            (None, Some(b)) => out.push(format!("+{b}")),
            (None, None) => {}
        }
    }
    (out.join("\n"), String::new(), 1)
}

pub fn cmd_seq(args: &[String]) -> (String, String, i32) {
    let nums: Vec<i64> = args.iter().filter_map(|a| a.parse().ok()).collect();
    let (start, step, end) = match nums.as_slice() {
        [e] => (1, 1, *e),
        [s, e] => (*s, 1, *e),
        [s, st, e] => (*s, *st, *e),
        _ => return (String::new(), "seq: invalid operands".to_owned(), 1),
    };
    if step == 0 {
        return (String::new(), "seq: zero step".to_owned(), 1);
    }
    let mut out = Vec::new();
    let mut cur = start;
    while (step > 0 && cur <= end) || (step < 0 && cur >= end) {
        out.push(cur.to_string());
        cur += step;
        if out.len() >= 10_000 {
            break;
        }
    }
    (out.join("\n"), String::new(), 0)
}

pub fn cmd_env(state: &ShellState, args: &[String]) -> (String, String, i32) {
    if let Some(key) = args.first() {
        return match state.env.get(key) {
            Some(val) => (val.clone(), String::new(), 0),
            None => (String::new(), String::new(), 1),
        };
    }
    let lines: Vec<String> = state.env.iter().map(|(k, v)| format!("{k}={v}")).collect();
    (lines.join("\n"), String::new(), 0)
}

pub fn cmd_nl(state: &ShellState, args: &[String], stdin: &str) -> (String, String, i32) {
    let path = args
        .iter()
        .find(|a| !a.starts_with('-'))
        .map(String::as_str);
    let Ok(text) = read_input(state, path, stdin) else {
        return (String::new(), "nl: file not found".to_owned(), 1);
    };
    let lines: Vec<String> = text
        .lines()
        .enumerate()
        .map(|(i, line)| format!("{:>6}\t{line}", i + 1))
        .collect();
    (lines.join("\n"), String::new(), 0)
}

pub fn cmd_tac(state: &ShellState, args: &[String], stdin: &str) -> (String, String, i32) {
    let path = args
        .iter()
        .find(|a| !a.starts_with('-'))
        .map(String::as_str);
    let Ok(text) = read_input(state, path, stdin) else {
        return (String::new(), "tac: file not found".to_owned(), 1);
    };
    let lines: Vec<&str> = text.lines().rev().collect();
    (lines.join("\n"), String::new(), 0)
}

pub fn cmd_rev(state: &ShellState, args: &[String], stdin: &str) -> (String, String, i32) {
    let path = args
        .iter()
        .find(|a| !a.starts_with('-'))
        .map(String::as_str);
    let Ok(text) = read_input(state, path, stdin) else {
        return (String::new(), "rev: file not found".to_owned(), 1);
    };
    let lines: Vec<String> = text
        .lines()
        .map(|line| line.chars().rev().collect())
        .collect();
    (lines.join("\n"), String::new(), 0)
}
