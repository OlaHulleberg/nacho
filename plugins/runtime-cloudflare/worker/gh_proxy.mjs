const CAPABILITY_PATTERN = /^ngit1_[0-9a-f]{64}$/;
const SAFE_SESSION = /^[A-Za-z0-9_-]{1,256}$/;
const MAX_BODY_BYTES = 2 * 1024 * 1024;

function errorResponse(status, code, message) {
  return new Response(JSON.stringify({ error: code, message }), {
    status,
    headers: {
      "content-type": "application/json",
      "cache-control": "no-store",
    },
  });
}

function validPublicOrigin(url) {
  if (url.username || url.password) return false;
  if (url.protocol === "https:") {
    const host = url.hostname.toLowerCase();
    return Boolean(host) && host !== "nacho.internal" && !host.endsWith(".internal");
  }
  if (url.protocol === "http:") {
    const host = url.hostname.toLowerCase();
    return host === "localhost" || host === "127.0.0.1";
  }
  return false;
}

function parseGhPath(pathname) {
  if (!pathname.startsWith("/gh/v1/")) {
    return { error: "not_found", message: "Not found." };
  }
  const raw = pathname.slice("/gh/v1/".length);
  if (!raw || raw.includes("\\") || raw.includes("\0") || /\s/.test(raw)) {
    return { error: "invalid_path", message: "Invalid GitHub CLI path." };
  }
  const separator = raw.indexOf("/");
  if (separator <= 0) {
    return { error: "invalid_path", message: "Invalid GitHub CLI path." };
  }
  const session = raw.slice(0, separator);
  const rest = raw.slice(separator);
  if (!SAFE_SESSION.test(session)) {
    return { error: "invalid_session", message: "Invalid Cloud session id." };
  }
  if (["account-v1", "ui", "sandbox-pool"].includes(session)) {
    return { error: "forbidden_session", message: "Protected Cloud session id." };
  }
  if (!rest || rest.startsWith("//")) {
    return { error: "invalid_path", message: "Invalid GitHub CLI path." };
  }
  return { session, path: rest };
}

function parseCapability(header) {
  if (!header) return null;
  const match = /^(?:token|bearer)\s+(.+)$/i.exec(header.trim());
  if (!match || !CAPABILITY_PATTERN.test(match[1])) return null;
  return match[1];
}

async function readTextBounded(request, limit) {
  const lengthHeader = request.headers.get("content-length");
  if (lengthHeader) {
    const length = Number(lengthHeader);
    if (!Number.isFinite(length) || length < 0) {
      return { error: errorResponse(400, "invalid_request", "Invalid content length.") };
    }
    if (length > limit) {
      return { error: errorResponse(413, "payload_too_large", "Request body exceeds the limit.") };
    }
  }
  if (!request.body) return { value: null };
  const reader = request.body.getReader();
  const chunks = [];
  let total = 0;
  while (true) {
    const result = await reader.read();
    if (result.done) break;
    const chunk = result.value instanceof Uint8Array
      ? result.value
      : new Uint8Array(result.value);
    total += chunk.length;
    if (total > limit) {
      try { await reader.cancel(); } catch {}
      return { error: errorResponse(413, "payload_too_large", "Request body exceeds the limit.") };
    }
    chunks.push(chunk);
  }
  const merged = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    merged.set(chunk, offset);
    offset += chunk.length;
  }
  return { value: new TextDecoder().decode(merged) };
}

async function sessionCall(env, sessionId, path, body) {
  const namespace = env?.NACHO_SESSION;
  if (!namespace) {
    return { status: 502, value: { error: "git_authority_unavailable", message: "Session binding is unavailable." } };
  }
  const normalized = sessionId.toLowerCase();
  for (const named of ["account-v1", "ui", "sandbox-pool"]) {
    try {
      if (namespace.idFromName(named).toString() === normalized) {
        return { status: 403, value: { error: "forbidden_session", message: "Protected session id." } };
      }
    } catch {}
  }
  let id;
  try {
    id = namespace.idFromString(normalized);
  } catch {
    return { status: 400, value: { error: "invalid_session", message: "Invalid Cloud session id." } };
  }
  let stub;
  try {
    stub = namespace.get(id);
  } catch {
    return { status: 502, value: { error: "git_authority_unavailable", message: "Session authority is unavailable." } };
  }
  const init = {
    method: "POST",
    headers: {
      "content-type": "application/json",
      "x-nacho-internal": "1",
    },
    body: JSON.stringify(body),
  };
  let response;
  try {
    response = await stub.fetch(new Request(`https://nacho.internal${path}`, init));
  } catch {
    return { status: 502, value: { error: "git_authority_unavailable", message: "Session authority is unavailable." } };
  }
  let value = {};
  try {
    value = await response.json();
  } catch {}
  return { status: response.status, value };
}

function errorFromSession(result) {
  const code = result.value?.error || "gh_authority_error";
  const message = result.value?.message || "Cloud GitHub CLI authorization failed.";
  if (result.status === 403) return errorResponse(403, code, message);
  if (result.status === 409) return errorResponse(409, code, message);
  if (result.status === 404) return errorResponse(404, code, message);
  if (result.status === 400 || result.status === 413) return errorResponse(result.status, code, message);
  if (result.status === 502 && ["github_binary_not_negotiated", "github_asset_download_failed"].includes(code)) {
    return errorResponse(502, code, message);
  }
  return errorResponse(502, "git_authority_unavailable", message);
}

function acceptsBinary(accept) {
  return accept.split(",").some(item =>
    item.split(";", 1)[0].trim().toLowerCase() === "application/octet-stream"
  );
}

function decodeBase64(value) {
  if (value === "") return new Uint8Array();
  if (!/^[A-Za-z0-9+/]+={0,2}$/.test(value) || value.length % 4 !== 0) {
    return null;
  }
  try {
    const binary = atob(value);
    const bytes = new Uint8Array(binary.length);
    for (let index = 0; index < binary.length; index += 1) {
      bytes[index] = binary.charCodeAt(index);
    }
    return bytes;
  } catch {
    return null;
  }
}

export async function handleGhProxy(request, env) {
  const url = new URL(request.url);
  if (!validPublicOrigin(url)) {
    return errorResponse(403, "invalid_origin", "Cloud GitHub CLI requires the public HTTPS Worker origin.");
  }
  const parsed = parseGhPath(url.pathname);
  if (parsed.error) {
    return errorResponse(parsed.error === "not_found" ? 404 : 400, parsed.error, parsed.message);
  }
  const capability = parseCapability(request.headers.get("authorization"));
  if (!capability) {
    return errorResponse(401, "unauthorized", "Cloud GitHub CLI authentication failed.");
  }
  const method = request.method.toUpperCase();
  if (!["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"].includes(method)) {
    return errorResponse(405, "method_not_allowed", "Unsupported GitHub CLI HTTP method.");
  }
  let body = null;
  if (method !== "GET" && method !== "HEAD") {
    const raw = await readTextBounded(request, MAX_BODY_BYTES);
    if (raw.error) return raw.error;
    body = raw.value;
  }
  const accept = (request.headers.get("accept") || "").trim() || "application/vnd.github+json";
  const result = await sessionCall(env, parsed.session, "/internal/git/gh", {
    capability,
    method,
    accept,
    path: parsed.path + url.search,
    body,
  });
  if (result.status !== 200) {
    return errorFromSession(result);
  }
  const value = result.value || {};
  if (!Number.isInteger(value.status) || value.status < 100 || value.status > 599) {
    return errorResponse(502, "git_authority_unavailable", "Cloud GitHub API returned an invalid response.");
  }
  const headers = new Headers();
  if (value.headers && typeof value.headers === "object") {
    for (const [name, item] of Object.entries(value.headers)) {
      if (typeof item === "string") {
        try { headers.set(name, item); } catch {}
      }
    }
  }
  headers.set("cache-control", "no-store");
  const nullBody = method === "HEAD" || [204, 205, 304].includes(value.status);
  const bodyBase64 = typeof value.body_base64 === "string" ? value.body_base64 : null;
  if (!nullBody && acceptsBinary(accept) && value.status >= 200 && value.status < 300 && bodyBase64 === null) {
    return errorResponse(502, "github_binary_not_negotiated", "GitHub API returned JSON metadata instead of the requested binary asset.");
  }
  let responseBody = typeof value.body === "string" ? value.body : null;
  if (nullBody) {
    responseBody = null;
  } else if (bodyBase64 !== null) {
    responseBody = decodeBase64(bodyBase64);
    if (responseBody === null) {
      return errorResponse(502, "git_authority_unavailable", "Cloud GitHub API returned invalid base64.");
    }
  }
  return new Response(responseBody, { status: value.status, headers });
}
