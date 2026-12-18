use super::ShellState;
use super::parser::resolve_path;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetRequest {
    pub method: String,
    pub url: String,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub head_only: bool,
    #[serde(default)]
    pub user_agent: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetResponse {
    #[serde(default)]
    pub status: u16,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub error_code: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurlSpec {
    pub url: String,
    pub method: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<String>,
    pub output_path: Option<String>,
    pub write_out: Option<String>,
    pub user_agent: Option<String>,
    pub flags: CurlFlags,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CurlFlags {
    pub include_headers: bool,
    pub head_only: bool,
}

#[derive(Default)]
struct CurlBuilder {
    url: Option<String>,
    method: String,
    headers: Vec<(String, String)>,
    body: Option<String>,
    output_path: Option<String>,
    write_out: Option<String>,
    user_agent: Option<String>,
    flags: CurlFlags,
}

impl CurlBuilder {
    fn new() -> Self {
        Self {
            method: "GET".to_owned(),
            ..Self::default()
        }
    }

    fn apply_flag(&mut self, arg: &str, next: Option<&String>) -> bool {
        match arg {
            "-X" | "--request" => {
                if let Some(m) = next {
                    self.method = m.to_ascii_uppercase();
                }
                true
            }
            "-H" | "--header" => {
                if let Some(h) = next
                    && let Some((k, v)) = h.split_once(':')
                {
                    self.headers
                        .push((k.trim().to_owned(), v.trim().to_owned()));
                }
                true
            }
            "-d" | "--data" | "--data-raw" | "--data-binary" => {
                if let Some(d) = next {
                    self.body = Some(d.clone());
                    if self.method == "GET" {
                        self.method = "POST".to_owned();
                    }
                }
                true
            }
            "-o" | "--output" => {
                self.output_path = next.cloned();
                true
            }
            "-w" | "--write-out" => {
                self.write_out = next.cloned();
                true
            }
            "-A" | "--user-agent" => {
                self.user_agent = next.cloned();
                true
            }
            "-m" | "--max-time" | "--connect-timeout" | "-u" | "--user" => true,
            _ => false,
        }
    }
}

pub fn parse_curl_args(args: &[String]) -> Result<CurlSpec, String> {
    let mut builder = CurlBuilder::new();
    let mut idx = 0;
    while idx < args.len() {
        let arg = args[idx].as_str();
        if builder.apply_flag(arg, args.get(idx + 1)) {
            idx += 2;
            continue;
        }
        match arg {
            "--include" => builder.flags.include_headers = true,
            "--head" => {
                builder.flags.head_only = true;
                builder.method = "HEAD".to_owned();
            }
            other if other.starts_with("--") => {}
            other if other.starts_with('-') && other.len() > 1 => {
                apply_short_flags(&other[1..], &mut builder.flags, &mut builder.method);
            }
            other => builder.url = Some(other.to_owned()),
        }
        idx += 1;
    }
    let Some(url) = builder.url else {
        return Err("curl: missing URL".to_owned());
    };
    Ok(CurlSpec {
        url,
        method: builder.method,
        headers: builder.headers,
        body: builder.body,
        output_path: builder.output_path,
        write_out: builder.write_out,
        user_agent: builder.user_agent,
        flags: builder.flags,
    })
}

fn apply_short_flags(chars: &str, flags: &mut CurlFlags, method: &mut String) {
    for ch in chars.chars() {
        match ch {
            'i' => flags.include_headers = true,
            'I' => {
                flags.head_only = true;
                *method = "HEAD".to_owned();
            }
            _ => {}
        }
    }
}

pub fn format_write_out(
    template: &str,
    status: u16,
    bytes: usize,
    url: &str,
    elapsed_ms: f64,
) -> String {
    let secs = format!("{:.6}", elapsed_ms / 1000.0);
    template
        .replace("\\n", "\n")
        .replace("\\t", "\t")
        .replace("%{http_code}", &status.to_string())
        .replace("%{response_code}", &status.to_string())
        .replace("%{size_download}", &bytes.to_string())
        .replace("%{url_effective}", url)
        .replace("%{time_total}", &secs)
        .replace("%{remote_ip}", "cloudflare-edge")
        .trim_end_matches('\n')
        .to_owned()
}

pub fn extract_dns_target(cmd: &str, args: &[String]) -> Option<(String, String)> {
    let mut record = "A".to_owned();
    let mut host = None;
    let slice = if cmd == "getent" {
        if args.first().map(String::as_str) != Some("hosts") {
            return None;
        }
        &args[1..]
    } else {
        args
    };
    for raw in slice {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.starts_with('-')
            || trimmed.starts_with('+')
            || trimmed.starts_with('@')
        {
            continue;
        }
        let upper = trimmed.to_ascii_uppercase();
        if matches!(upper.as_str(), "A" | "AAAA" | "CNAME" | "TXT" | "MX" | "NS") && host.is_some()
        {
            record = upper;
        } else if host.is_none() {
            host = Some(trimmed.to_owned());
        }
    }
    host.map(|h| (h, record))
}

pub fn cmd_curl(state: &mut ShellState, args: &[String]) -> (String, String, i32) {
    let spec = match parse_curl_args(args) {
        Ok(spec) => spec,
        Err(err) => return (String::new(), err, 2),
    };
    let request = NetRequest {
        method: spec.method.clone(),
        url: spec.url.clone(),
        headers: spec.headers.clone(),
        body: spec.body.clone(),
        head_only: spec.flags.head_only,
        user_agent: spec.user_agent.clone(),
    };
    let Some(response) = state.take_network(request) else {
        return (String::new(), String::new(), 0);
    };
    if let Some(message) = response.error {
        return (
            String::new(),
            format!("curl: {message}"),
            response.error_code,
        );
    }
    let out = finalize_curl_output(state, &spec, &response, 0.0);
    (out, String::new(), 0)
}

fn finalize_curl_output(
    state: &mut ShellState,
    spec: &CurlSpec,
    response: &NetResponse,
    elapsed_ms: f64,
) -> String {
    let status = response.status;
    let mut out = String::new();
    if spec.flags.include_headers || spec.flags.head_only {
        out.push_str(&format!("HTTP {status}\n"));
        for (k, v) in &response.headers {
            out.push_str(&format!("{k}: {v}\n"));
        }
        out.push('\n');
    }
    match spec.output_path.as_deref() {
        Some("/dev/null") => {}
        Some(path) => {
            let key = resolve_path(&state.cwd, path);
            state.write_file(&key, response.body.clone());
        }
        None if !spec.flags.head_only => out.push_str(&response.body),
        None => {}
    }
    if let Some(tpl) = spec.write_out.as_deref() {
        let formatted = format_write_out(tpl, status, response.body.len(), &spec.url, elapsed_ms);
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&formatted);
    }
    out
}

pub fn cmd_dns(state: &mut ShellState, cmd: &str, args: &[String]) -> (String, String, i32) {
    let Some((host, record)) = extract_dns_target(cmd, args) else {
        return (String::new(), format!("{cmd}: missing host"), 2);
    };
    let mut lines = Vec::new();
    let types: Vec<String> = if cmd == "getent" {
        vec!["A".to_owned(), "AAAA".to_owned()]
    } else {
        vec![record]
    };
    for rtype in types {
        let url = format!("https://cloudflare-dns.com/dns-query?name={host}&type={rtype}");
        let request = NetRequest {
            method: "GET".to_owned(),
            url,
            headers: vec![("accept".to_owned(), "application/dns-json".to_owned())],
            body: None,
            head_only: false,
            user_agent: None,
        };
        let Some(response) = state.take_network(request) else {
            return (String::new(), String::new(), 0);
        };
        if response.error.is_some() {
            continue;
        }
        let Ok(parsed) = serde_json::from_str::<Value>(&response.body) else {
            continue;
        };
        let answers = parsed
            .get("Answer")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| item.get("data").and_then(Value::as_str))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for data in answers {
            if cmd == "getent" {
                lines.push(format!("{data} {host}"));
            } else {
                lines.push(format!("{host}\t{rtype}\t{data}"));
            }
        }
    }
    if lines.is_empty() {
        (
            String::new(),
            format!("{cmd}: no DNS records for {host}"),
            1,
        )
    } else {
        (lines.join("\n"), String::new(), 0)
    }
}
