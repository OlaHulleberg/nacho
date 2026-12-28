const MAX_RECEIVE_PREFIX = 64 * 1024;
const MAX_INTENT_BODY = 1024 * 1024;
const MAX_SHALLOW_LINES = 64;
const MAX_BRANCH_LENGTH = 255;
const CAPABILITY_PATTERN = /^ngit1_[0-9a-f]{64}$/;
const SAFE_SEGMENT = /^[A-Za-z0-9._-]+$/;
const SAFE_SESSION = /^[A-Za-z0-9_-]{1,256}$/;
const ALLOWED_CAPABILITIES = new Set([
  "report-status",
  "report-status-v2",
  "side-band-64k",
  "quiet",
  "ofs-delta",
  "object-format=sha1",
]);
const HOP_METHOD_HEADERS = [
  "x-http-method-override",
  "x-method-override",
  "x-http-method",
];

function errorResponse(status, code, message, extraHeaders = {}) {
  return new Response(JSON.stringify({ error: code, message }), {
    status,
    headers: {
      "content-type": "application/json",
      "cache-control": "no-store",
      ...extraHeaders,
    },
  });
}

function challengeResponse() {
  return errorResponse(401, "unauthorized", "Cloud Git authentication failed.", {
    "www-authenticate": 'Basic realm="Nacho Git"',
  });
}

function hasUnsafeChars(value) {
  return /[\x00-\x1f\x7f\s\\]/.test(value);
}

export function validPublicRequestOrigin(url) {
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

export function parseGitPath(pathname) {
  if (!pathname.startsWith("/git/v1/")) {
    return { error: "not_found", message: "Not found." };
  }
  if (pathname.includes("\\") || pathname.includes("\0") || hasUnsafeChars(pathname)) {
    return { error: "invalid_path", message: "Invalid Git path." };
  }
  const raw = pathname.slice("/git/v1/".length);
  if (!raw || raw.endsWith("/") || raw.includes("//")) {
    return { error: "invalid_path", message: "Invalid Git path." };
  }
  const parts = raw.split("/");
  if (parts.length < 4) {
    return { error: "invalid_path", message: "Invalid Git path." };
  }
  const [session, owner, repoRaw, ...tail] = parts;
  if (!SAFE_SESSION.test(session)) {
    return { error: "invalid_session", message: "Invalid Cloud session id." };
  }
  if (["account-v1", "ui", "sandbox-pool"].includes(session)) {
    return { error: "forbidden_session", message: "Protected Cloud session id." };
  }
  if (!owner || owner === "." || owner === ".." || !SAFE_SEGMENT.test(owner)) {
    return { error: "invalid_repository", message: "Invalid repository owner." };
  }
  let repo = repoRaw;
  if (repo.endsWith(".git")) repo = repo.slice(0, -4);
  if (!repo || repo === "." || repo === ".." || !SAFE_SEGMENT.test(repo) || repo.endsWith(".git")) {
    return { error: "invalid_repository", message: "Invalid repository name." };
  }
  let endpoint;
  if (tail.length === 2 && tail[0] === "info" && tail[1] === "refs") {
    endpoint = "info/refs";
  } else if (
    tail.length === 1 &&
    ["git-upload-pack", "git-receive-pack", "nacho-intent"].includes(tail[0])
  ) {
    endpoint = tail[0];
  } else {
    return { error: "not_found", message: "Unsupported Git endpoint." };
  }
  return { session, owner, repo, endpoint };
}

export function parseGitQuery(search, endpoint) {
  if (!search) {
    return { service: null };
  }
  if (!search.startsWith("?")) {
    return { error: "invalid_query", message: "Invalid Git query." };
  }
  const raw = search.slice(1);
  const pairs = raw.split("&");
  const seen = new Set();
  let service = null;
  for (const pair of pairs) {
    const index = pair.indexOf("=");
    if (index <= 0) {
      return { error: "invalid_query", message: "Invalid Git query." };
    }
    const key = pair.slice(0, index);
    const value = pair.slice(index + 1);
    if (seen.has(key)) {
      return { error: "invalid_query", message: "Duplicate Git query key." };
    }
    seen.add(key);
    if (key !== "service") {
      return { error: "invalid_query", message: "Unsupported Git query key." };
    }
    if (!["git-upload-pack", "git-receive-pack"].includes(value)) {
      return { error: "invalid_query", message: "Unsupported Git service." };
    }
    service = value;
  }
  if (endpoint !== "info/refs") {
    return { error: "invalid_query", message: "Query is only supported for discovery." };
  }
  if (!service) {
    return { error: "invalid_query", message: "Missing Git service." };
  }
  return { service };
}

function decodeBase64Strict(value) {
  if (!value || !/^[A-Za-z0-9+/]+={0,2}$/.test(value) || value.length % 4 !== 0) {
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

export function parseBasicCapability(header) {
  if (!header || !/^Basic\s+/i.test(header)) {
    return { error: "unauthorized" };
  }
  const encoded = header.replace(/^Basic\s+/i, "").trim();
  const bytes = decodeBase64Strict(encoded);
  if (!bytes) return { error: "unauthorized" };
  let text;
  try {
    text = new TextDecoder("utf-8", { fatal: true }).decode(bytes);
  } catch {
    return { error: "unauthorized" };
  }
  const separator = text.indexOf(":");
  if (separator <= 0) return { error: "unauthorized" };
  const username = text.slice(0, separator);
  const credential = text.slice(separator + 1);
  if ((username !== "nacho" && username !== "x-access-token") || !CAPABILITY_PATTERN.test(credential)) {
    return { error: "unauthorized" };
  }
  return { capability: credential };
}

export function hasMethodOverride(headers) {
  return HOP_METHOD_HEADERS.some((name) => headers.has(name));
}

export function safeGitProtocol(headers) {
  const value = headers.get("git-protocol");
  if (!value) return null;
  if (value.length > 64 || !/^[A-Za-z0-9=._-]+$/.test(value)) {
    return "";
  }
  return value;
}

export function validateContentType(headers, endpoint) {
  if (endpoint === "git-upload-pack") {
    const raw = (headers.get("content-type") || "").split(";")[0].trim().toLowerCase();
    if (raw !== "application/x-git-upload-pack-request") {
      return false;
    }
  }
  if (endpoint === "git-receive-pack") {
    const raw = (headers.get("content-type") || "").split(";")[0].trim().toLowerCase();
    if (raw !== "application/x-git-receive-pack-request") {
      return false;
    }
  }
  return true;
}

class ByteReader {
  constructor(stream) {
    this.reader = stream.getReader();
    this.buffer = new Uint8Array(0);
    this.done = false;
    this.consumed = [];
    this.consumedBytes = 0;
  }

  async fill(minimum) {
    while (this.buffer.length < minimum && !this.done) {
      const result = await this.reader.read();
      if (result.done) {
        this.done = true;
        break;
      }
      const chunk = result.value instanceof Uint8Array
        ? result.value
        : new Uint8Array(result.value);
      if (this.buffer.length === 0) {
        this.buffer = chunk;
      } else {
        const merged = new Uint8Array(this.buffer.length + chunk.length);
        merged.set(this.buffer, 0);
        merged.set(chunk, this.buffer.length);
        this.buffer = merged;
      }
    }
    return this.buffer.length >= minimum;
  }

  async peekByte() {
    return this.fill(1);
  }

  async take(count) {
    if (!(await this.fill(count))) return null;
    const out = this.buffer.slice(0, count);
    this.buffer = this.buffer.slice(count);
    this.consumed.push(out);
    this.consumedBytes += out.length;
    if (this.consumedBytes > MAX_RECEIVE_PREFIX) {
      throw Object.assign(new Error("receive-pack prefix too large"), { status: 413, code: "prefix_too_large" });
    }
    return out;
  }

  prefix() {
    const out = new Uint8Array(this.consumedBytes);
    let offset = 0;
    for (const chunk of this.consumed) {
      out.set(chunk, offset);
      offset += chunk.length;
    }
    return out;
  }

  remainingStream() {
    const reader = this;
    return new ReadableStream({
      async pull(controller) {
        if (reader.buffer.length > 0) {
          const chunk = reader.buffer.slice(0, 64 * 1024);
          reader.buffer = reader.buffer.slice(chunk.length);
          controller.enqueue(chunk);
          return;
        }
        if (reader.done) {
          controller.close();
          return;
        }
        const result = await reader.reader.read();
        if (result.done) {
          reader.done = true;
          controller.close();
        } else {
          controller.enqueue(result.value);
        }
      },
      async cancel() {
        try {
          await reader.reader.cancel();
        } catch {}
      },
    });
  }
}

function asciiBytes(text) {
  const out = new Uint8Array(text.length);
  for (let index = 0; index < text.length; index += 1) {
    out[index] = text.charCodeAt(index);
  }
  return out;
}

function bytesAscii(bytes) {
  if (bytes.some((byte) => byte > 0x7f)) return null;
  let out = "";
  for (const byte of bytes) out += String.fromCharCode(byte);
  return out;
}

async function readPacket(reader) {
  const header = await reader.take(4);
  if (!header) {
    return { type: "eof" };
  }
  const text = bytesAscii(header);
  if (!text || !/^[0-9a-f]{4}$/.test(text)) {
    return { error: { status: 400, code: "invalid_pktline", message: "Invalid pkt-line length." } };
  }
  const length = parseInt(text, 16);
  if (length === 0) {
    return { type: "flush" };
  }
  if (length < 4 || length > 65520) {
    return { error: { status: 400, code: "invalid_pktline", message: "Invalid pkt-line length." } };
  }
  const payload = await reader.take(length - 4);
  if (!payload) {
    return { error: { status: 400, code: "invalid_pktline", message: "Truncated pkt-line." } };
  }
  return { type: "data", payload };
}

function validOid(oid) {
  return /^[0-9a-f]{40}$/.test(oid);
}

function validateBranch(branch) {
  if (!branch || branch.length > MAX_BRANCH_LENGTH) return false;
  if (
    branch.startsWith("/") ||
    branch.endsWith("/") ||
    branch.endsWith(".") ||
    branch.includes("..") ||
    branch.includes("@{") ||
    branch === "@" ||
    /[~^:?*[\]\\\x00-\x1f\x7f\s]/.test(branch)
  ) {
    return false;
  }
  return branch.split("/").every((part) =>
    part.length > 0 && part !== "." && part !== ".." && !part.startsWith(".") && !part.endsWith(".lock")
  );
}

function validateCapabilities(raw) {
  let text = raw;
  if (text.endsWith("\n")) text = text.slice(0, -1);
  if (text.includes("\n") || text.includes("\r")) return null;
  if (text.startsWith(" ")) text = text.slice(1);
  if (!text) return [];
  const tokens = text.split(" ");
  const seen = new Set();
  const caps = [];
  for (const token of tokens) {
    if (!token || seen.has(token)) return null;
    seen.add(token);
    if (ALLOWED_CAPABILITIES.has(token)) {
      caps.push(token);
      continue;
    }
    if (token.startsWith("agent=")) {
      const value = token.slice("agent=".length);
      if (!value || value.length > 64 || !/^[A-Za-z0-9._/-]+$/.test(value)) return null;
      caps.push(token);
      continue;
    }
    return null;
  }
  return caps;
}

function parseUpdateParts(text) {
  const parts = text.split(" ");
  if (parts.length !== 3 || parts.some((part) => !part)) {
    return { error: { status: 400, code: "invalid_command", message: "Expected ref update command." } };
  }
  const [oldOid, newOid, refName] = parts;
  if (!validOid(oldOid) || !validOid(newOid)) {
    return { error: { status: 400, code: "invalid_oid", message: "Invalid update object id." } };
  }
  const zero = "0".repeat(40);
  if ((oldOid === zero && newOid === zero) || oldOid === newOid) {
    return { error: { status: 400, code: "invalid_oid", message: "Invalid update object id." } };
  }
  let name;
  if (refName.startsWith("refs/heads/")) {
    name = refName.slice("refs/heads/".length);
  } else if (refName.startsWith("refs/tags/")) {
    name = refName.slice("refs/tags/".length);
  } else {
    return { error: { status: 400, code: "unsupported_ref", message: "Only branch and tag updates are supported." } };
  }
  if (!validateBranch(name)) {
    return { error: { status: 400, code: "invalid_ref", message: "Invalid Git ref." } };
  }
  return {
    oldOid,
    newOid,
    refName,
    branch: refName.startsWith("refs/heads/") ? name : null,
  };
}

function parseCommandPacket(payload) {
  const text = bytesAscii(payload);
  if (text === null) {
    return { error: { status: 400, code: "invalid_command", message: "Invalid receive-pack command." } };
  }
  const nul = text.indexOf("\0");
  if (nul <= 0) {
    return { error: { status: 400, code: "invalid_command", message: "Missing capability separator." } };
  }
  const parsed = parseUpdateParts(text.slice(0, nul));
  if (parsed.error) return parsed;
  const capabilities = validateCapabilities(text.slice(nul + 1));
  if (!capabilities) {
    return { error: { status: 400, code: "unsupported_capability", message: "Unsupported receive-pack capability." } };
  }
  return { ...parsed, capabilities };
}

function parseFollowingCommandPacket(payload) {
  const text = bytesAscii(payload);
  if (text === null || text.includes("\0")) {
    return { error: { status: 400, code: "invalid_command", message: "Invalid receive-pack command." } };
  }
  return parseUpdateParts(text);
}

async function parseShallowLine(payload) {
  const text = bytesAscii(payload);
  if (text === null) return false;
  const trimmed = text.endsWith("\n") ? text.slice(0, -1) : text;
  return /^shallow [0-9a-f]{40}$/.test(trimmed);
}

function streamWithPrefix(prefix, reader) {
  const remaining = reader.remainingStream();
  const upstreamReader = remaining.getReader();
  let sentPrefix = false;
  return new ReadableStream({
    async pull(controller) {
      try {
        if (!sentPrefix) {
          sentPrefix = true;
          if (prefix.length > 0) controller.enqueue(prefix);
          return;
        }
        const result = await upstreamReader.read();
        if (result.done) controller.close();
        else controller.enqueue(result.value);
      } catch (error) {
        controller.error(error);
      }
    },
    async cancel() {
      await upstreamReader.cancel();
    },
  });
}

export async function parseReceivePack(stream) {
  if (!stream) {
    return { error: { status: 400, code: "invalid_receive_pack", message: "Empty receive-pack request." } };
  }
  let reader;
  try {
    reader = new ByteReader(stream);
  } catch {
    return { error: { status: 400, code: "invalid_receive_pack", message: "Invalid receive-pack stream." } };
  }
  try {
    if (!(await reader.peekByte())) {
      return { error: { status: 400, code: "invalid_receive_pack", message: "Empty receive-pack request." } };
    }
    let packet = await readPacket(reader);
    if (packet.error) return packet;
    if (packet.type === "flush") {
      if (!(await reader.peekByte())) {
        return { probe: true };
      }
      return { error: { status: 400, code: "invalid_receive_pack", message: "Flush followed by data is not a probe." } };
    }
    if (packet.type === "eof") {
      return { error: { status: 400, code: "invalid_receive_pack", message: "Truncated receive-pack request." } };
    }
    let shallow = 0;
    while (await parseShallowLine(packet.payload)) {
      shallow += 1;
      if (shallow > MAX_SHALLOW_LINES) {
        return { error: { status: 400, code: "invalid_receive_pack", message: "Too many shallow lines." } };
      }
      packet = await readPacket(reader);
      if (packet.error) return packet;
      if (packet.type !== "data") {
        return { error: { status: 400, code: "invalid_receive_pack", message: "Missing branch update command." } };
      }
    }
    const command = parseCommandPacket(packet.payload);
    if (command.error) return command;
    const commands = [command];
    while (true) {
      const next = await readPacket(reader);
      if (next.error) return next;
      if (next.type === "flush") break;
      if (next.type !== "data") {
        return { error: { status: 400, code: "invalid_receive_pack", message: "Expected flush after update commands." } };
      }
      if (commands.length >= 64) {
        return { error: { status: 400, code: "invalid_receive_pack", message: "Too many ref updates." } };
      }
      const parsed = parseFollowingCommandPacket(next.payload);
      if (parsed.error) return parsed;
      commands.push(parsed);
    }
    const packHeader = await reader.take(4);
    const deleteOnly = commands.every((item) => item.newOid === "0".repeat(40));
    if (!packHeader && deleteOnly) {
      return {
        probe: false,
        prefix: reader.prefix(),
        stream: streamWithPrefix(reader.prefix(), reader),
        ...command,
        commands,
      };
    }
    if (!packHeader || bytesAscii(packHeader) !== "PACK") {
      return { error: { status: 400, code: "invalid_pack", message: "Expected PACK after receive-pack prefix." } };
    }
    return {
      probe: false,
      prefix: reader.prefix(),
      stream: streamWithPrefix(reader.prefix(), reader),
      ...command,
      commands,
    };
  } catch (error) {
    if (error && error.status) {
      return { error: { status: error.status, code: error.code, message: error.message } };
    }
    return { error: { status: 400, code: "invalid_receive_pack", message: "Invalid receive-pack stream." } };
  }
}

async function readBoundedJson(request, limit) {
  const lengthHeader = request.headers.get("content-length");
  if (lengthHeader) {
    const length = Number(lengthHeader);
    if (!Number.isFinite(length) || length < 0) {
      return { error: { status: 400, code: "invalid_request", message: "Invalid content length." } };
    }
    if (length > limit) {
      return { error: { status: 413, code: "payload_too_large", message: "Request body exceeds the limit." } };
    }
  }
  const reader = request.body ? request.body.getReader() : null;
  if (!reader) {
    return { error: { status: 400, code: "invalid_request", message: "Missing request body." } };
  }
  const chunks = [];
  let total = 0;
  while (true) {
    const result = await reader.read();
    if (result.done) break;
    const chunk = result.value instanceof Uint8Array ? result.value : new Uint8Array(result.value);
    total += chunk.length;
    if (total > limit) {
      try { await reader.cancel(); } catch {}
      return { error: { status: 413, code: "payload_too_large", message: "Request body exceeds the limit." } };
    }
    chunks.push(chunk);
  }
  const merged = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    merged.set(chunk, offset);
    offset += chunk.length;
  }
  try {
    return { value: JSON.parse(new TextDecoder().decode(merged)) };
  } catch {
    return { error: { status: 400, code: "invalid_request", message: "Invalid JSON request body." } };
  }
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

function upstreamUrl(owner, repo, endpoint, service) {
  const tail = endpoint === "info/refs"
    ? `info/refs?service=${service}`
    : endpoint;
  return `https://github.com/${owner}/${repo}.git/${tail}`;
}

function upstreamHeaders(request, endpoint, service, authorization, gitProtocol) {
  const headers = new Headers();
  headers.set("user-agent", "nacho-git-proxy/0.1");
  headers.set("accept-encoding", "identity");
  if (endpoint === "git-upload-pack") {
    headers.set("accept", "application/x-git-upload-pack-result");
  } else if (endpoint === "git-receive-pack") {
    headers.set("accept", "application/x-git-receive-pack-result");
  } else if (endpoint === "info/refs") {
    const accept = service === "git-receive-pack"
      ? "application/x-git-receive-pack-advertisement"
      : "application/x-git-upload-pack-advertisement";
    headers.set("accept", accept);
  }
  if (endpoint === "git-upload-pack") {
    headers.set("content-type", "application/x-git-upload-pack-request");
  } else if (endpoint === "git-receive-pack") {
    headers.set("content-type", "application/x-git-receive-pack-request");
  }
  if (authorization) headers.set("authorization", authorization);
  if (gitProtocol) headers.set("git-protocol", gitProtocol);
  return headers;
}

function safeUpstreamResponse(upstream, endpoint) {
  if (upstream.status >= 300 && upstream.status < 400) {
    return errorResponse(502, "github_redirect_rejected", "GitHub redirect was rejected.");
  }
  if ([401, 403, 404].includes(upstream.status)) {
    return errorResponse(403, "github_access_denied", "GitHub denied access to this repository.");
  }
  if (upstream.status >= 500) {
    return errorResponse(502, "github_upstream_error", "GitHub upstream request failed.");
  }
  if (!upstream.ok) {
    return errorResponse(502, "github_upstream_error", "GitHub upstream rejected the request.");
  }
  const headers = new Headers();
  const contentType = upstream.headers.get("content-type");
  if (contentType && /^(application\/x-git-|text\/plain)/i.test(contentType.trim())) {
    headers.set("content-type", contentType);
  } else if (endpoint === "git-upload-pack") {
    headers.set("content-type", "application/x-git-upload-pack-result");
  } else if (endpoint === "git-receive-pack") {
    headers.set("content-type", "application/x-git-receive-pack-result");
  }
  headers.set("cache-control", "private, no-store");
  headers.set("pragma", "no-cache");
  return new Response(upstream.body, {
    status: upstream.status,
    headers,
  });
}

function fixedLengthBody(stream, length) {
  if (typeof FixedLengthStream !== "undefined" && Number.isFinite(length) && length >= 0) {
    const fixed = new FixedLengthStream(length);
    stream.pipeTo(fixed.writable).catch(() => {});
    return fixed.readable;
  }
  return stream;
}

async function uploadBody(stream, signal) {
  const reader = stream.getReader();
  const parts = [];
  let length = 0;
  const abort = () => { void reader.cancel(signal.reason).catch(() => {}); };
  signal?.addEventListener("abort", abort, {once:true});
  try {
    for (;;) {
      signal?.throwIfAborted();
      const { value, done } = await reader.read();
      signal?.throwIfAborted();
      if (done) return () => new Blob(parts).stream();
      length += value.byteLength;
      if (length > 1024 * 1024) {
        await reader.cancel();
        throw new Error("Git upload exceeds declared size");
      }
      parts.push(value);
    }
  } finally {
    signal?.removeEventListener("abort",abort);
    reader.releaseLock();
  }
}

function pause(ms, signal) {
  return new Promise((resolve, reject) => {
    signal?.throwIfAborted();
    const abort = () => {
      clearTimeout(timer);
      reject(signal.reason);
    };
    const timer = setTimeout(() => {
      signal?.removeEventListener("abort", abort);
      resolve();
    }, ms);
    signal?.addEventListener("abort", abort, { once: true });
  });
}

async function fetchUpstreamWithRetry(url, makeInit, replayable, signal) {
  for (let attempt = 0; ; ++attempt) {
    signal?.throwIfAborted();
    const last = !replayable || attempt >= 2;
    try {
      const response = await fetch(url, makeInit());
      if (last || ![500,502,503,504,520,521,522,523,524].includes(response.status)) return response;
      await response.body?.cancel();
    } catch (error) {
      if (last || signal?.aborted || error.name === "AbortError") throw error;
    }
    await pause(120 * 2 ** attempt + Math.random() * 60, signal);
  }
}

async function forwardUpstream(request, endpoint, service, owner, repo, authorization, gitProtocol, body, signal) {
  const raw = request.headers.get("content-length");
  const length = raw && /^\d+$/.test(raw) ? Number(raw) : null;
  if (body && endpoint === "git-upload-pack" && length !== null && length <= 1048576) {
    body = await uploadBody(body, signal);
  }
  const replayable = endpoint === "info/refs" || typeof body === "function";
  const upstream = await fetchUpstreamWithRetry(upstreamUrl(owner, repo, endpoint, service), () => {
    const headers = upstreamHeaders(request, endpoint, service, authorization, gitProtocol);
    const init = { method: request.method, headers, redirect: "manual", signal };
    if (body) {
      init.body = fixedLengthBody(replayable ? body() : body, length ?? NaN);
      init.duplex = "half";
      if (length !== null && typeof FixedLengthStream === "undefined") {
        headers.set("content-length", String(length));
      }
    }
    return init;
  }, replayable, signal);
  if (!upstream.ok) await upstream.body?.cancel().catch(() => {});
  return safeUpstreamResponse(upstream, endpoint);
}

function errorFromSession(result) {
  const code = result.value?.error || "git_authority_error";
  const message = result.value?.message || "Cloud Git authorization failed.";
  if (result.status === 403) {
    return errorResponse(403, code, message);
  }
  if (result.status === 409) {
    return errorResponse(409, code, message);
  }
  if (result.status === 404) {
    return errorResponse(404, code, message);
  }
  if (result.status === 400 || result.status === 413) {
    return errorResponse(result.status, code, message);
  }
  return errorResponse(502, "git_authority_unavailable", message);
}

function validUpstreamMetadata(value) {
  return typeof value?.authorization === "string"
    ? value.authorization.startsWith("Basic ")
    : value?.authorization === null || value?.authorization === undefined;
}

async function handleAuthorize(env, session, capability, method, endpoint, service, owner, repo) {
  const result = await sessionCall(env, session, "/internal/git/authorize", {
    capability,
    method,
    endpoint,
    service: service ?? null,
    owner,
    repo,
  });
  if (result.status !== 200 || !result.value?.ok) {
    return { error: errorFromSession(result) };
  }
  const value = result.value;
  if (value.owner !== owner || value.repo !== repo) {
    return { error: errorResponse(403, "repository_mismatch", "Cloud Git binding does not match repository.") };
  }
  if (!validUpstreamMetadata(value)) {
    return { error: errorResponse(502, "git_authority_unavailable", "Invalid upstream authorization response.") };
  }
  if (!value.anonymous && !value.authorization) {
    return { error: errorResponse(502, "git_authority_unavailable", "Missing upstream authorization.") };
  }
  return {
    authorization: value.anonymous ? null : value.authorization,
  };
}

async function handleIntent(request, env, parsed, capability, owner, repo) {
  const raw = (request.headers.get("content-type") || "").split(";")[0].trim().toLowerCase();
  if (raw !== "application/json") {
    return errorResponse(415, "unsupported_media_type", "Expected JSON proof payload.");
  }
  const body = await readBoundedJson(request, MAX_INTENT_BODY);
  if (body.error) return errorResponse(body.error.status, body.error.code, body.error.message);
  const proof = body.value;
  if (!proof || typeof proof !== "object" || Array.isArray(proof)) {
    return errorResponse(400, "invalid_request", "Invalid JSON proof payload.");
  }
  const payload = {
    capability,
    owner,
    repo,
    branch: proof.branch ?? "",
    ref_name: proof.ref_name ?? "",
    old_oid: proof.old_oid,
    new_oid: proof.new_oid,
    commits: proof.commits ?? [],
    shallow: proof.shallow === true,
  };
  const result = await sessionCall(env, parsed.session, "/internal/git/intent", payload);
  if (result.status >= 400) {
    return errorFromSession(result);
  }
  return new Response(JSON.stringify(result.value), {
    status: result.status,
    headers: {
      "content-type": "application/json",
      "cache-control": "no-store",
    },
  });
}

export async function handleGitProxy(request, env) {
  const url = new URL(request.url);
  if (!validPublicRequestOrigin(url)) {
    return errorResponse(403, "invalid_origin", "Cloud Git requires the public HTTPS Worker origin.");
  }
  const parsed = parseGitPath(url.pathname);
  if (parsed.error) {
    return errorResponse(parsed.error === "not_found" ? 404 : 400, parsed.error, parsed.message);
  }
  if (hasMethodOverride(request.headers)) {
    return errorResponse(400, "invalid_request", "Method override headers are not supported.");
  }
  const auth = parseBasicCapability(request.headers.get("authorization"));
  if (!auth.capability) {
    return challengeResponse();
  }
  const query = parseGitQuery(url.search, parsed.endpoint);
  if (query.error) {
    return errorResponse(400, query.error, query.message);
  }
  const method = request.method.toUpperCase();
  if (parsed.endpoint === "info/refs") {
    if (method !== "GET" || !query.service) {
      return errorResponse(405, "method_not_allowed", "Discovery requires GET with a service query.");
    }
  } else if (parsed.endpoint === "nacho-intent") {
    if (method !== "POST") {
      return errorResponse(405, "method_not_allowed", "Intent requires POST.");
    }
    return handleIntent(request, env, parsed, auth.capability, parsed.owner, parsed.repo);
  } else {
    if (query.service) {
      return errorResponse(400, "invalid_query", "Query is only supported for discovery.");
    }
    if (method !== "POST") {
      return errorResponse(405, "method_not_allowed", "Git RPC requires POST.");
    }
    if (!validateContentType(request.headers, parsed.endpoint)) {
      return errorResponse(415, "unsupported_media_type", "Invalid Git content type.");
    }
  }
  const gitProtocol = safeGitProtocol(request.headers);
  if (gitProtocol === "") {
    return errorResponse(400, "invalid_header", "Invalid Git-Protocol header.");
  }
  if (parsed.endpoint === "git-receive-pack") {
    const parsedPack = await parseReceivePack(request.body);
    if (parsedPack.error) {
      return errorResponse(parsedPack.error.status, parsedPack.error.code, parsedPack.error.message);
    }
    if (parsedPack.probe) {
      return new Response(null, {
        status: 200,
        headers: {
          "content-type": "application/x-git-receive-pack-result",
          "cache-control": "private, no-store",
        },
      });
    }
    let upstreamAuthorization = null;
    let upstreamAnonymous = false;
    for (const command of parsedPack.commands ?? [parsedPack]) {
      const claim = await sessionCall(env, parsed.session, "/internal/git/claim", {
        capability: auth.capability,
        owner: parsed.owner,
        repo: parsed.repo,
        ref_name: command.refName,
        old_oid: command.oldOid,
        new_oid: command.newOid,
      });
      if (claim.status !== 200 || !claim.value?.ok) {
        return errorFromSession(claim);
      }
      if (claim.value.owner !== parsed.owner || claim.value.repo !== parsed.repo) {
        return errorResponse(403, "repository_mismatch", "Cloud Git binding does not match repository.");
      }
      if (!validUpstreamMetadata(claim.value) || (!claim.value.anonymous && !claim.value.authorization)) {
        return errorResponse(502, "git_authority_unavailable", "Missing upstream authorization.");
      }
      upstreamAnonymous = claim.value.anonymous === true;
      upstreamAuthorization = claim.value.anonymous ? null : claim.value.authorization;
    }
    try {
      return await forwardUpstream(
        request,
        parsed.endpoint,
        null,
        parsed.owner,
        parsed.repo,
        upstreamAnonymous ? null : upstreamAuthorization,
        gitProtocol,
        parsedPack.stream,
        request.signal,
      );
    } catch {
      return errorResponse(502, "github_upstream_error", "GitHub upstream request failed.");
    }
  }
  const authorize = await handleAuthorize(
    env,
    parsed.session,
    auth.capability,
    method,
    parsed.endpoint,
    query.service,
    parsed.owner,
    parsed.repo,
  );
  if (authorize.error) return authorize.error;
  try {
    return await forwardUpstream(
      request,
      parsed.endpoint,
      parsed.endpoint === "info/refs" ? query.service : null,
      parsed.owner,
      parsed.repo,
      authorize.authorization,
      gitProtocol,
      parsed.endpoint === "git-upload-pack" ? request.body : null,
      request.signal,
    );
  } catch {
    return errorResponse(502, "github_upstream_error", "GitHub upstream request failed.");
  }
}

export const _test = {
  MAX_RECEIVE_PREFIX,
  parseShallowLine,
  validateCapabilities,
  parseCommandPacket,
  validateBranch,
  asciiBytes,
  bytesAscii,
};
