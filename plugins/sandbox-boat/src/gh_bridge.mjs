import fs from "node:fs";
import http from "node:http";
import https from "node:https";

const socketPath = process.argv[2] || "/tmp/nacho-gh/gh.sock";
const endpointPath = "/tmp/nacho-gh/endpoint";

function readEndpoint() {
  try {
    return fs.readFileSync(endpointPath, "utf8").trim();
  } catch {
    return "";
  }
}

function sendError(res, status, code, message) {
  if (res.headersSent) {
    res.end();
    return;
  }
  const body = JSON.stringify({ error: code, message });
  res.writeHead(status, {
    "content-type": "application/json",
    "content-length": Buffer.byteLength(body),
    connection: "close",
  });
  res.end(body);
}

const server = http.createServer((req, res) => {
  const endpoint = readEndpoint();
  if (!endpoint) {
    sendError(res, 503, "github_cli_unavailable", "GitHub CLI is not configured for this session.");
    return;
  }
  let target;
  try {
    target = new URL(endpoint);
  } catch {
    sendError(res, 503, "github_cli_unavailable", "GitHub CLI endpoint is invalid.");
    return;
  }
  const basePath = target.pathname.replace(/\/$/, "");
  const requestPath = basePath + (req.url || "/");
  const headers = {};
  for (const [key, value] of Object.entries(req.headers)) {
    if (value === undefined) continue;
    const lower = key.toLowerCase();
    if (lower === "host" || lower === "connection" || lower === "keep-alive") continue;
    if (lower === "accept-encoding") continue;
    headers[lower] = value;
  }
  const options = {
    protocol: target.protocol,
    hostname: target.hostname,
    port: target.port || (target.protocol === "https:" ? 443 : 80),
    method: req.method,
    path: requestPath,
    headers,
  };
  const client = target.protocol === "https:" ? https : http;
  const upstream = client.request(options, upstreamRes => {
    const responseHeaders = {};
    for (const [key, value] of Object.entries(upstreamRes.headers)) {
      if (value === undefined) continue;
      const lower = key.toLowerCase();
      if (lower === "connection" || lower === "keep-alive" || lower === "transfer-encoding") continue;
      responseHeaders[key] = value;
    }
    res.writeHead(upstreamRes.statusCode || 502, responseHeaders);
    upstreamRes.pipe(res);
  });
  upstream.on("error", error => {
    const message = String(error && error.message ? error.message : error);
    sendError(res, 502, "github_cli_unavailable", message);
  });
  req.on("error", () => {
    try { upstream.destroy(); } catch {}
  });
  req.pipe(upstream);
});

try {
  fs.unlinkSync(socketPath);
} catch {}
server.listen(socketPath, () => {
  try { fs.chmodSync(socketPath, 0o600); } catch {}
});
