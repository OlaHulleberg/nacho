use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ChainOp {
    Always,
    And,
    Or,
}

#[derive(Default)]
pub struct Redirects {
    pub stdout_path: Option<(String, bool)>,
    pub stdin_path: Option<String>,
    pub stderr_to_stdout: bool,
    pub stderr_null: bool,
}

pub struct ParsedStage {
    pub assignments: Vec<(String, String)>,
    pub argv: Vec<String>,
    pub redirects: Redirects,
}

pub fn split_chains(input: &str) -> Vec<(ChainOp, String)> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut next_op = ChainOp::Always;
    let mut chars = input.chars().peekable();
    let mut quote: Option<char> = None;
    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            if ch == '\\'
                && q == '"'
                && let Some(escaped) = chars.next()
            {
                current.push(ch);
                current.push(escaped);
                continue;
            }
            if ch == q {
                quote = None;
            }
            current.push(ch);
            continue;
        }
        if ch == '\\'
            && let Some(escaped) = chars.next()
        {
            current.push(ch);
            current.push(escaped);
        } else if matches!(ch, '\'' | '"') {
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
    if !trimmed.is_empty() && !trimmed.starts_with('#') {
        out.push((op, trimmed.to_owned()));
    }
    current.clear();
}

pub fn split_pipes(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            if ch == '\\'
                && q == '"'
                && let Some(escaped) = chars.next()
            {
                current.push(ch);
                current.push(escaped);
                continue;
            }
            if ch == q {
                quote = None;
            }
            current.push(ch);
        } else if ch == '\\'
            && let Some(escaped) = chars.next()
        {
            current.push(ch);
            current.push(escaped);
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

pub fn parse_stage(
    stage: &str,
    env: &BTreeMap<String, String>,
    last_code: i32,
    cwd: &str,
    known: &BTreeSet<String>,
) -> ParsedStage {
    let raw_tokens = tokenize(stage, env, last_code);
    let mut assignments = Vec::new();
    let mut argv = Vec::new();
    let mut redirects = Redirects::default();
    let mut iter = raw_tokens.into_iter();
    while let Some((tok, quoted)) = iter.next() {
        if handle_redirect(&tok, &mut iter, &mut redirects) {
            continue;
        }
        if argv.is_empty()
            && !quoted
            && let Some((k, v)) = parse_assignment(&tok)
        {
            assignments.push((k, v));
            continue;
        }
        if !quoted && has_glob(&tok) {
            let matches = expand_glob(&tok, cwd, known);
            if matches.is_empty() {
                argv.push(tok);
            } else {
                argv.extend(matches);
            }
        } else {
            argv.push(tok);
        }
    }
    ParsedStage {
        assignments,
        argv,
        redirects,
    }
}

fn handle_redirect(
    tok: &str,
    iter: &mut std::vec::IntoIter<(String, bool)>,
    redirects: &mut Redirects,
) -> bool {
    match tok {
        ">" | ">>" | "1>" | "1>>" => {
            if let Some((path, _)) = iter.next() {
                redirects.stdout_path = Some((path, tok.ends_with(">>")));
            }
            true
        }
        "<" => {
            if let Some((path, _)) = iter.next() {
                redirects.stdin_path = Some(path);
            }
            true
        }
        "2>&1" => {
            redirects.stderr_to_stdout = true;
            true
        }
        "2>" | "2>>" => {
            if let Some((path, _)) = iter.next()
                && path == "/dev/null"
            {
                redirects.stderr_null = true;
            }
            true
        }
        _ if tok == "2>/dev/null" => {
            redirects.stderr_null = true;
            true
        }
        _ => false,
    }
}

pub fn parse_assignment(token: &str) -> Option<(String, String)> {
    let (key, val) = token.split_once('=')?;
    let valid = !key.is_empty()
        && key.chars().enumerate().all(|(i, c)| {
            (i == 0 && (c.is_ascii_alphabetic() || c == '_'))
                || (i > 0 && (c.is_ascii_alphanumeric() || c == '_'))
        });
    valid.then(|| (key.to_owned(), val.to_owned()))
}

fn tokenize(input: &str, env: &BTreeMap<String, String>, last_code: i32) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut active_quote: Option<char> = None;
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if let Some(q) = active_quote {
            if ch == q {
                active_quote = None;
            } else if q == '"' && ch == '\\' {
                if let Some(esc) = chars.next() {
                    cur.push(esc);
                }
            } else if q == '"' && ch == '$' {
                expand_var(&mut chars, env, last_code, &mut cur);
            } else {
                cur.push(ch);
            }
            continue;
        }
        if matches!(ch, '\'' | '"') {
            active_quote = Some(ch);
            quoted = true;
        } else if ch == '\\' {
            if let Some(esc) = chars.next() {
                cur.push(esc);
                quoted = true;
            }
        } else if ch == '$' {
            expand_var(&mut chars, env, last_code, &mut cur);
        } else if ch.is_whitespace() {
            flush_tok(&mut out, &mut cur, &mut quoted);
        } else if ch == '>' || ch == '<' {
            flush_redirect_char(ch, &mut chars, &mut out, &mut cur, &mut quoted);
        } else {
            cur.push(ch);
        }
    }
    flush_tok(&mut out, &mut cur, &mut quoted);
    out
}

fn flush_redirect_char(
    ch: char,
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    out: &mut Vec<(String, bool)>,
    cur: &mut String,
    quoted: &mut bool,
) {
    if cur == "2" && ch == '>' {
        cur.push('>');
        while let Some(&next) = chars.peek() {
            if next.is_whitespace() {
                break;
            }
            cur.push(next);
            let _ = chars.next();
        }
        flush_tok(out, cur, quoted);
        return;
    }
    flush_tok(out, cur, quoted);
    if ch == '>' && chars.peek() == Some(&'>') {
        let _ = chars.next();
        out.push((">>".to_owned(), false));
    } else {
        out.push((ch.to_string(), false));
    }
}

fn flush_tok(out: &mut Vec<(String, bool)>, cur: &mut String, quoted: &mut bool) {
    if !cur.is_empty() || *quoted {
        out.push((std::mem::take(cur), *quoted));
        *quoted = false;
    }
}

fn expand_var(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    env: &BTreeMap<String, String>,
    last_code: i32,
    out: &mut String,
) {
    if chars.peek() == Some(&'?') {
        let _ = chars.next();
        out.push_str(&last_code.to_string());
        return;
    }
    let braced = chars.peek() == Some(&'{');
    if braced {
        let _ = chars.next();
    }
    let mut name = String::new();
    while let Some(&ch) = chars.peek() {
        if braced && ch == '}' {
            let _ = chars.next();
            break;
        }
        if ch.is_ascii_alphanumeric() || ch == '_' {
            name.push(ch);
            let _ = chars.next();
        } else {
            break;
        }
    }
    if name.is_empty() {
        out.push('$');
    } else if let Some(val) = env.get(&name) {
        out.push_str(val);
    }
}

pub fn has_glob(token: &str) -> bool {
    token.contains('*') || token.contains('?')
}

pub fn expand_glob(pattern: &str, cwd: &str, known: &BTreeSet<String>) -> Vec<String> {
    let dir_only = pattern.ends_with('/');
    let trimmed = pattern.trim_end_matches('/');
    let full_pat = resolve_path(cwd, trimmed);
    let prefix = if cwd.is_empty() {
        String::new()
    } else {
        format!("{cwd}/")
    };
    let mut hits = BTreeSet::new();
    if dir_only {
        for dir in collect_virtual_dirs(known) {
            if glob_match(&full_pat, &dir) {
                let display = strip_cwd_prefix(&dir, &prefix, pattern);
                hits.insert(format!("{display}/"));
            }
        }
        return hits.into_iter().collect();
    }
    for path in known {
        if glob_match(&full_pat, path) {
            hits.insert(strip_cwd_prefix(path, &prefix, pattern));
        }
    }
    hits.into_iter().collect()
}

fn strip_cwd_prefix(path: &str, prefix: &str, pattern: &str) -> String {
    if !pattern.starts_with('/') && !prefix.is_empty() {
        path.strip_prefix(prefix).unwrap_or(path).to_owned()
    } else {
        path.to_owned()
    }
}

fn collect_virtual_dirs(known: &BTreeSet<String>) -> BTreeSet<String> {
    let mut dirs = BTreeSet::new();
    for path in known {
        let mut cur = String::new();
        let parts: Vec<&str> = path.split('/').collect();
        for seg in parts.iter().take(parts.len().saturating_sub(1)) {
            if cur.is_empty() {
                cur.push_str(seg);
            } else {
                cur.push('/');
                cur.push_str(seg);
            }
            dirs.insert(cur.clone());
        }
    }
    dirs
}

pub fn glob_match(pattern: &str, text: &str) -> bool {
    let pat: Vec<char> = pattern.chars().collect();
    let txt: Vec<char> = text.chars().collect();
    glob_match_slice(&pat, &txt)
}

fn glob_match_slice(pat: &[char], txt: &[char]) -> bool {
    if pat.is_empty() {
        return txt.is_empty();
    }
    if pat.len() >= 2 && pat[0] == '*' && pat[1] == '*' {
        let rest = if pat.len() >= 3 && pat[2] == '/' {
            &pat[3..]
        } else {
            &pat[2..]
        };
        if glob_match_slice(rest, txt) {
            return true;
        }
        return !txt.is_empty() && glob_match_slice(pat, &txt[1..]);
    }
    if pat[0] == '*' {
        if glob_match_slice(&pat[1..], txt) {
            return true;
        }
        return !txt.is_empty() && txt[0] != '/' && glob_match_slice(pat, &txt[1..]);
    }
    if pat[0] == '?' {
        return !txt.is_empty() && txt[0] != '/' && glob_match_slice(&pat[1..], &txt[1..]);
    }
    !txt.is_empty() && pat[0] == txt[0] && glob_match_slice(&pat[1..], &txt[1..])
}

pub fn resolve_path(cwd: &str, raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "." {
        return cwd.to_owned();
    }
    let combined = if let Some(rest) = trimmed
        .strip_prefix("/workspace/")
        .or_else(|| trimmed.strip_prefix("/home/user/workspace/"))
    {
        rest.to_owned()
    } else if trimmed == "/home/user/workspace"
        || trimmed == "/workspace"
        || trimmed == "/"
        || trimmed == "~"
    {
        String::new()
    } else if let Some(rest) = trimmed.strip_prefix('/') {
        rest.to_owned()
    } else if cwd.is_empty() {
        trimmed.to_owned()
    } else {
        format!("{cwd}/{trimmed}")
    };
    let mut parts: Vec<&str> = Vec::new();
    for segment in combined.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                let _ = parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}
