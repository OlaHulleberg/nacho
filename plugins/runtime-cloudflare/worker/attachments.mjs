const LIMIT = 512 * 1024 * 1024;
const PART = 8 * 1024 * 1024;
const ROUTE = /^\/attachments\/v1\/([a-f0-9]{64})\/(part|file)\/([a-f0-9]+)$/;
const OUTPUT_KEY = /^nacho\/outputs\/v1\/[a-f0-9]{64}\/[a-f0-9]{64}$/;

function failure(status = 404, headers = {}) {
  return new Response(null, {status, headers: {"cache-control": "no-store", ...headers}});
}

export async function storeContainerFile(port, bucket, request) {
  const {key, path} = await request.json();
  if (!bucket || !OUTPUT_KEY.test(key)) return failure();
  const response = await port.fetch(new Request("http://sandbox.internal/stream-file", {
    method: "POST", headers: {"content-type": "application/json", "x-nacho-session-id": request.headers.get("x-nacho-session-id") ?? ""}, body: JSON.stringify({path}),
  }));
  if (!response.ok) return failure(response.status);
  const size = Number(response.headers.get("content-length") ?? -1);
  if (!Number.isSafeInteger(size) || size < 0 || size > LIMIT) {
    await response.body?.cancel();
    return failure(413);
  }
  if (size === 0) {
    await bucket.put(key, new Uint8Array());
  } else {
    const {writable, readable} = new FixedLengthStream(size);
    await Promise.all([response.body.pipeTo(writable), bucket.put(key, readable)]);
  }
  return Response.json({ok: true});
}

export async function importContainerFile(port, bucket, request) {
  const {object: {key, size_bytes: size, etag}, path} = await request.json();
  if (!bucket || !OUTPUT_KEY.test(key) || !Number.isSafeInteger(size) || size < 0 || size > LIMIT) {
    return failure();
  }
  const object = await bucket.get(key);
  if (!object || object.size !== size || object.etag !== etag) {
    await object?.body?.cancel();
    return failure();
  }
  const headers = {"content-type": "application/octet-stream", "x-file-size": String(size), "x-nacho-session-id": request.headers.get("x-nacho-session-id") ?? ""};
  const url = "http://sandbox.internal/import-file?path=" + encodeURIComponent(path);
  if (!size) {
    await object.body.cancel();
    return port.fetch(new Request(url, {method: "POST", headers}));
  }
  const {readable, writable} = new FixedLengthStream(size);
  const result = port.fetch(new Request(url, {method: "POST", headers, body: readable, duplex: "half"}));
  const [response] = await Promise.all([result, object.body.pipeTo(writable)]);
  return response;
}

async function resolve(env, owner, token) {
  if (!/^[a-f0-9]{64}$/.test(token)) return null;
  const ns = env.NACHO_SESSION;
  const session = ns.get(ns.idFromString(owner));
  const result = await session.fetch("https://nacho.internal/internal/output-ticket", {
    method: "POST", headers: {"x-output-ticket": token},
  });
  return result.ok ? result.json() : null;
}

function rangeFor(range, size) {
  const match = /^bytes=(\d*)-(\d*)$/.exec(range);
  if (!match || (!match[1] && !match[2])) return null;
  const offset = match[1] ? Number(match[1]) : Math.max(0, size - Number(match[2]));
  const last = match[1] && match[2] ? Math.min(size - 1, Number(match[2])) : size - 1;
  return offset <= last ? {offset, length: last + 1 - offset} : null;
}

async function download(request, bucket, grant) {
  const {key, size_bytes: size, etag} = grant.read;
  const header = request.headers.get("range");
  const range = header && rangeFor(header, size);
  if (header && !range) return failure(416, {"content-range": "bytes */" + size});
  const head = request.method === "HEAD";
  const object = head ? await bucket.head(key) : await bucket.get(key, range ? {range} : {});
  if (!object || object.etag !== etag || object.size !== size) {
    await object?.body?.cancel();
    return failure();
  }
  const name = encodeURIComponent(grant.name).replace(/['()*]/g, c => "%" + c.charCodeAt(0).toString(16));
  const headers = new Headers({
    "cache-control": "private, no-store",
    "referrer-policy": "no-referrer",
    "x-content-type-options": "nosniff",
    "content-type": "application/octet-stream",
    "content-disposition": "attachment; filename*=UTF-8''" + name,
    "accept-ranges": "bytes",
    "content-length": String(range ? range.length : size),
    "etag": object.httpEtag,
  });
  if (range) {
    headers.set("content-range", "bytes " + range.offset + "-" + (range.offset + range.length - 1) + "/" + size);
  }
  return new Response(head ? null : object.body, {status: range ? 206 : 200, headers});
}

async function upload(request, bucket, grant, part) {
  const length = Number(request.headers.get("content-length"));
  if (!request.body || !Number.isSafeInteger(length) || length < 1 || length > PART ||
      !Number.isInteger(part) || part < 1 || part > LIMIT / PART) {
    return failure(413);
  }
  const multipart = bucket.resumeMultipartUpload(grant.write.key, grant.write.upload_id);
  const {etag} = await multipart.uploadPart(part, request.body);
  return Response.json({etag}, {headers: {"cache-control": "no-store"}});
}

export async function handleAttachment(request, env) {
  const match = ROUTE.exec(new URL(request.url).pathname);
  if (!match || !env.NACHO_STORAGE) return failure();
  const [, owner, kind, value] = match;
  const write = kind === "part";
  const token = write ? /^Bearer ([a-f0-9]{64})$/.exec(request.headers.get("authorization"))?.[1] : value;
  let grant;
  try {
    grant = await resolve(env, owner, token);
  } catch {
    return failure();
  }
  if (write && grant?.write && request.method === "PUT") {
    return upload(request, env.NACHO_STORAGE, grant, Number(value));
  }
  if (!write && grant?.read && ["GET", "HEAD"].includes(request.method)) {
    return download(request, env.NACHO_STORAGE, grant);
  }
  return failure();
}
