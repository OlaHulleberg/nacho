use super::ShellState;
#[cfg(target_arch = "wasm32")]
use super::parser::resolve_path;

#[cfg(target_arch = "wasm32")]
use serde_json::Value;
#[cfg(target_arch = "wasm32")]
use wasm_bindgen::JsValue;
#[cfg(target_arch = "wasm32")]
use worker::{AbortController, Fetch, Headers, Method, Request, RequestInit};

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
                    self.headers.push((k.trim().to_owned(), v.trim().to_owned()));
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

#[cfg(any(target_arch = "wasm32", test))]
pub fn format_write_out(template: &str, status: u16, bytes: usize, url: &str, elapsed_ms: f64) -> String {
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
        if trimmed.is_empty() || trimmed.starts_with('-') || trimmed.starts_with('+') || trimmed.starts_with('@') {
            continue;
        }
        let upper = trimmed.to_ascii_uppercase();
        if matches!(upper.as_str(), "A" | "AAAA" | "CNAME" | "TXT" | "MX" | "NS") && host.is_some() {
            record = upper;
        } else if host.is_none() {
            host = Some(trimmed.to_owned());
        }
    }
    host.map(|h| (h, record))
}

#[cfg(not(target_arch = "wasm32"))]
pub async fn cmd_curl(_state: &mut ShellState, args: &[String]) -> (String, String, i32) {
    match parse_curl_args(args) {
        Ok(_) => (
            String::new(),
            "curl: unavailable outside wasm runtime".to_owned(),
            1,
        ),
        Err(err) => (String::new(), err, 2),
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub async fn cmd_dns(cmd: &str, args: &[String]) -> (String, String, i32) {
    match extract_dns_target(cmd, args) {
        Some(_) => (
            String::new(),
            format!("{cmd}: unavailable outside wasm runtime"),
            1,
        ),
        None => (String::new(), format!("{cmd}: missing host"), 2),
    }
}

#[cfg(target_arch = "wasm32")]
fn parse_http_method(raw: &str) -> Method {
    match raw {
        "POST" => Method::Post,
        "PUT" => Method::Put,
        "PATCH" => Method::Patch,
        "DELETE" => Method::Delete,
        "HEAD" => Method::Head,
        "OPTIONS" => Method::Options,
        _ => Method::Get,
    }
}

#[cfg(target_arch = "wasm32")]
pub async fn cmd_curl(state: &mut ShellState, args: &[String]) -> (String, String, i32) {
    let spec = match parse_curl_args(args) {
        Ok(spec) => spec,
        Err(err) => return (String::new(), err, 2),
    };
    let start_ms = js_sys::Date::now();
    let request = match build_curl_request(&spec) {
        Ok(req) => req,
        Err(err) => return (String::new(), err, 3),
    };
    let (response, body) = match fetch_text(request, spec.flags.head_only).await {
        Ok(pair) => pair,
        Err((message, code)) => return (String::new(), format!("curl: {message}"), code),
    };
    let elapsed_ms = (js_sys::Date::now() - start_ms).max(0.0);
    let out = finalize_curl_output(state, &spec, &response, &body, elapsed_ms);
    (out, String::new(), 0)
}

#[cfg(target_arch = "wasm32")]
async fn fetch_text(
    request: Request,
    head_only: bool,
) -> Result<(worker::Response, String), (String, i32)> {
    let controller = AbortController::default();
    let signal = controller.signal();
    let work = async {
        let mut response = Fetch::Request(request)
            .send_with_signal(&signal)
            .await
            .map_err(|e| (e.to_string(), 7))?;
        let text = if head_only {
            String::new()
        } else {
            response.text().await.map_err(|e| (e.to_string(), 18))?
        };
        Ok((response, text))
    };
    crate::deadline::within(crate::deadline::DEFAULT_MS, work)
        .await
        .ok_or_else(|| {
            controller.abort();
            ("request timed out".to_owned(), 28)
        })?
}

#[cfg(target_arch = "wasm32")]
fn build_curl_request(spec: &CurlSpec) -> Result<Request, String> {
    let headers = Headers::new();
    let ua = spec
        .user_agent
        .as_deref()
        .unwrap_or("nacho-cf-curl/1.0");
    let _ = headers.set("user-agent", ua);
    for (key, value) in &spec.headers {
        let _ = headers.set(key, value);
    }
    let mut init = RequestInit::new();
    init.with_method(parse_http_method(&spec.method));
    init.with_headers(headers);
    if let Some(body) = &spec.body {
        init.with_body(Some(JsValue::from_str(body)));
    }
    Request::new_with_init(&spec.url, &init).map_err(|err| format!("curl: {err}"))
}

#[cfg(target_arch = "wasm32")]
fn finalize_curl_output(
    state: &mut ShellState,
    spec: &CurlSpec,
    response: &worker::Response,
    body: &str,
    elapsed_ms: f64,
) -> String {
    let status = response.status_code();
    let mut out = String::new();
    if spec.flags.include_headers || spec.flags.head_only {
        out.push_str(&format!("HTTP {status}\n"));
        for (k, v) in response.headers().entries() {
            out.push_str(&format!("{k}: {v}\n"));
        }
        out.push('\n');
    }
    match spec.output_path.as_deref() {
        Some("/dev/null") => {}
        Some(path) => {
            let key = resolve_path(&state.cwd, path);
            state.write_file(&key, body.to_owned());
        }
        None if !spec.flags.head_only => out.push_str(body),
        None => {}
    }
    if let Some(tpl) = spec.write_out.as_deref() {
        let formatted = format_write_out(tpl, status, body.len(), &spec.url, elapsed_ms);
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&formatted);
    }
    out
}

#[cfg(target_arch = "wasm32")]
pub async fn cmd_dns(cmd: &str, args: &[String]) -> (String, String, i32) {
    let Some((host, record)) = extract_dns_target(cmd, args) else {
        return (String::new(), format!("{cmd}: missing host"), 2);
    };
    let mut lines = Vec::new();
    let types: &[&str] = if cmd == "getent" {
        &["A", "AAAA"]
    } else {
        &[record.as_str()]
    };
    for rtype in types {
        if let Ok(answers) = doh_lookup(&host, rtype).await {
            for data in answers {
                if cmd == "getent" {
                    lines.push(format!("{data} {host}"));
                } else {
                    lines.push(format!("{host}\t{rtype}\t{data}"));
                }
            }
        }
    }
    if lines.is_empty() {
        (String::new(), format!("{cmd}: no DNS records for {host}"), 1)
    } else {
        (lines.join("\n"), String::new(), 0)
    }
}

#[cfg(target_arch = "wasm32")]
async fn doh_lookup(host: &str, rtype: &str) -> Result<Vec<String>, String> {
    let url = format!("https://cloudflare-dns.com/dns-query?name={host}&type={rtype}");
    let headers = Headers::new();
    let _ = headers.set("accept", "application/dns-json");
    let mut init = RequestInit::new();
    init.with_method(Method::Get);
    init.with_headers(headers);
    let req = Request::new_with_init(&url, &init).map_err(|e| e.to_string())?;
    let (_, text) = fetch_text(req, false)
        .await
        .map_err(|(message, _)| message)?;
    let parsed: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let out = parsed
        .get("Answer")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item.get("data").and_then(Value::as_str).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    Ok(out)
}
