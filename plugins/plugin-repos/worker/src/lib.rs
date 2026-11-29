use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use worker::{Context, Env, Headers, Method, Request, Response, Result, event};

const INDEX_JSON: &str = include_str!("../repo-index.json");

#[derive(Debug, Deserialize)]
struct RepoIndexView {
    repo: RepoMetaView,
    generated_at: String,
    #[serde(default)]
    plugins: Vec<PluginEntryView>,
}

#[derive(Debug, Deserialize)]
struct RepoMetaView {
    name: String,
    #[serde(default)]
    description: String,
    url: String,
    public_key: String,
}

#[derive(Debug, Deserialize)]
struct PluginEntryView {
    id: String,
    name: String,
    version: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    category: String,
    wasm_url: String,
    sha256: String,
    #[serde(default)]
    size_bytes: u64,
}

#[event(fetch)]
async fn fetch(req: Request, _env: Env, _ctx: Context) -> Result<Response> {
    if req.method() == Method::Options {
        return with_cors(Response::empty()?.with_status(204), "public, max-age=3600");
    }
    if req.method() != Method::Get && req.method() != Method::Head {
        return Response::error("Method Not Allowed", 405);
    }
    let path = req.path();
    match path.as_str() {
        "/index.json" => json_response(INDEX_JSON, "public, max-age=60, s-maxage=300"),
        "/pubkey" => pubkey_response(),
        "/health" => health_response(),
        "/" | "/index.html" => landing_response(),
        _ => Response::error("Not Found", 404),
    }
}

fn json_response(body: &str, cache_control: &str) -> Result<Response> {
    let mut resp = Response::ok(body)?;
    resp.headers_mut()
        .set("content-type", "application/json; charset=utf-8")?;
    with_cors(resp, cache_control)
}

fn pubkey_response() -> Result<Response> {
    let parsed: RepoIndexView =
        serde_json::from_str(INDEX_JSON).map_err(|err| worker::Error::RustError(err.to_string()))?;
    let fp = fingerprint_from_hex(&parsed.repo.public_key);
    let body = serde_json::to_string_pretty(&json!({
        "name": parsed.repo.name,
        "url": parsed.repo.url,
        "public_key": parsed.repo.public_key,
        "fingerprint": fp,
    }))
    .map_err(|err| worker::Error::RustError(err.to_string()))?;
    json_response(&body, "public, max-age=300, s-maxage=3600")
}

fn health_response() -> Result<Response> {
    let parsed: RepoIndexView =
        serde_json::from_str(INDEX_JSON).map_err(|err| worker::Error::RustError(err.to_string()))?;
    let body = serde_json::to_string(&json!({
        "ok": true,
        "plugins": parsed.plugins.len(),
        "generated_at": parsed.generated_at,
    }))
    .map_err(|err| worker::Error::RustError(err.to_string()))?;
    json_response(&body, "public, max-age=30")
}

fn landing_response() -> Result<Response> {
    let parsed: RepoIndexView =
        serde_json::from_str(INDEX_JSON).map_err(|err| worker::Error::RustError(err.to_string()))?;
    let html = render_landing_html(&parsed);
    let resp = Response::from_html(html)?;
    with_cors(resp.with_status(200), "public, max-age=60, s-maxage=300")
}

fn render_landing_html(index: &RepoIndexView) -> String {
    let fp = fingerprint_from_hex(&index.repo.public_key);
    let mut rows = String::new();
    for plugin in &index.plugins {
        let kb = plugin.size_bytes.div_ceil(1024);
        let short_sha: String = plugin.sha256.chars().take(12).collect();
        let sub = if plugin.summary.is_empty() {
            plugin.id.clone()
        } else {
            format!("{} · {}", plugin.id, plugin.summary)
        };
        rows.push_str(&format!(
            "<tr><td><strong>{}</strong><div class=\"sub\">{}</div></td>\
             <td><code>v{}</code></td><td>{}</td><td>{} KB</td>\
             <td><code>{}…</code></td><td><a href=\"{}\">.wasm</a></td></tr>",
            escape_html(&plugin.name),
            escape_html(&sub),
            escape_html(&plugin.version),
            escape_html(&plugin.category),
            kb,
            escape_html(&short_sha),
            escape_html(&plugin.wasm_url),
        ));
    }
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>{title}</title><style>\
         body{{margin:0;background:#09090b;color:#f4f5f7;font:14px/1.5 -apple-system,BlinkMacSystemFont,sans-serif}}\
         main{{max-width:920px;margin:0 auto;padding:40px 24px}}\
         h1{{margin:0 0 6px;font-size:24px}}p{{color:#9498a4;margin:0 0 20px}}\
         .card{{background:#111217;border:1px solid #22242b;border-radius:12px;padding:16px;margin-bottom:20px}}\
         code{{font-family:ui-monospace,SFMono-Regular,monospace;font-size:12px;color:#c7d2fe}}\
         table{{width:100%;border-collapse:collapse}}th,td{{text-align:left;padding:10px 8px;border-bottom:1px solid #22242b}}\
         th{{color:#9498a4;font-size:12px;font-weight:600}}.sub{{color:#9498a4;font-size:12px}}\
         a{{color:#818cf8;text-decoration:none}}a:hover{{text-decoration:underline}}\
         </style></head><body><main>\
         <h1>{title}</h1><p>{desc}</p>\
         <div class=\"card\"><div><strong>Repository URL:</strong> <code>{url}</code></div>\
         <div><strong>Ed25519 Fingerprint:</strong> <code>{fp}</code></div>\
         <div class=\"sub\" style=\"margin-top:8px\">Signed catalog: <a href=\"/index.json\">/index.json</a> · Public key: <a href=\"/pubkey\">/pubkey</a> · {count} plugins</div></div>\
         <div class=\"card\"><table><thead><tr><th>Plugin</th><th>Version</th><th>Category</th><th>Size</th><th>SHA-256</th><th>Release</th></tr></thead>\
         <tbody>{rows}</tbody></table></div></main></body></html>",
        title = escape_html(&index.repo.name),
        desc = escape_html(&index.repo.description),
        url = escape_html(&index.repo.url),
        fp = escape_html(&fp),
        count = index.plugins.len(),
        rows = rows,
    )
}

fn with_cors(mut resp: Response, cache_control: &str) -> Result<Response> {
    let headers: &mut Headers = resp.headers_mut();
    headers.set("access-control-allow-origin", "*")?;
    headers.set("access-control-allow-methods", "GET, HEAD, OPTIONS")?;
    headers.set("cache-control", cache_control)?;
    Ok(resp)
}

fn fingerprint_from_hex(pubkey_hex: &str) -> String {
    let Ok(bytes) = decode_hex(pubkey_hex.trim()) else {
        return String::new();
    };
    let digest = Sha256::digest(&bytes);
    let mut hex = String::with_capacity(32);
    for byte in &digest[..16] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02X}");
    }
    hex.as_bytes()
        .chunks(4)
        .filter_map(|chunk| std::str::from_utf8(chunk).ok())
        .collect::<Vec<_>>()
        .join(" ")
}

fn decode_hex(input: &str) -> std::result::Result<Vec<u8>, ()> {
    if !input.len().is_multiple_of(2) {
        return Err(());
    }
    let mut out = Vec::with_capacity(input.len() / 2);
    for pair in input.as_bytes().as_chunks::<2>().0 {
        let hi = nibble(pair[0])?;
        let lo = nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn nibble(ch: u8) -> std::result::Result<u8, ()> {
    match ch {
        b'0'..=b'9' => Ok(ch - b'0'),
        b'a'..=b'f' => Ok(ch - b'a' + 10),
        b'A'..=b'F' => Ok(ch - b'A' + 10),
        _ => Err(()),
    }
}

fn escape_html(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
