#[cfg(target_arch = "wasm32")]
use wasm_bindgen::JsValue;
#[cfg(target_arch = "wasm32")]
use worker::{Fetch, Headers, Method, Request, RequestInit};

#[cfg(not(target_arch = "wasm32"))]
pub async fn cmd_curl(_args: &[String]) -> (String, String, i32) {
    (
        String::new(),
        "curl: unavailable outside wasm runtime".to_owned(),
        1,
    )
}

#[cfg(target_arch = "wasm32")]
struct CurlSpec {
    url: String,
    method: Method,
    headers: Vec<(String, String)>,
    body: Option<String>,
    include_headers: bool,
    head_only: bool,
}

#[cfg(target_arch = "wasm32")]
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

#[cfg(target_arch = "wasm32")]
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

#[cfg(target_arch = "wasm32")]
pub async fn cmd_curl(args: &[String]) -> (String, String, i32) {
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
