import assert from "node:assert/strict";
import {
  handleGitProxy,
  parseGitPath,
  parseGitQuery,
  parseBasicCapability,
  parseReceivePack,
  hasMethodOverride,
  safeGitProtocol,
  validateContentType,
  validPublicRequestOrigin,
  _test,
} from "../git_proxy.mjs";

const CAP = "ngit1_" + "a".repeat(64);
const basic = "Basic " + Buffer.from("nacho:" + CAP).toString("base64");
const OLD = "1".repeat(40);
const NEW = "2".repeat(40);
const ZERO = "0".repeat(40);

function pkt(text) {
  const bytes = Buffer.from(text, "utf8");
  return Buffer.concat([Buffer.from((bytes.length + 4).toString(16).padStart(4, "0")), bytes]);
}
function flush() { return Buffer.from("0000"); }
function command(oldOid, newOid, ref, caps = "report-status side-band-64k object-format=sha1 agent=git/2.43") {
  return pkt(`${oldOid} ${newOid} ${ref}\0${caps}`);
}
function receiveBody(prefix = command(OLD, NEW, "refs/heads/main"), pack = Buffer.from("PACKpayload")) {
  return Buffer.concat([prefix, flush(), pack]);
}
function streamFromChunks(chunks) {
  const encoder = new TextEncoder();
  const data = chunks.map((chunk) => typeof chunk === "string" ? encoder.encode(chunk) : new Uint8Array(chunk));
  return new ReadableStream({
    start(controller) {
      for (const chunk of data) controller.enqueue(chunk);
      controller.close();
    },
  });
}
async function parseWithChunkSize(bytes, split) {
  const chunks = [];
  for (let offset = 0; offset < bytes.length; offset += split) {
    chunks.push(bytes.subarray(offset, offset + split));
  }
  return parseReceivePack(streamFromChunks(chunks));
}

for (const [path, expected] of [
  ["/git/v1/sess/owner/repo.git/info/refs", { session: "sess", owner: "owner", repo: "repo", endpoint: "info/refs" }],
  ["/git/v1/sess/owner/repo/git-upload-pack", { session: "sess", owner: "owner", repo: "repo", endpoint: "git-upload-pack" }],
  ["/git/v1/sess/owner/repo.git/git-receive-pack", { session: "sess", owner: "owner", repo: "repo", endpoint: "git-receive-pack" }],
  ["/git/v1/sess/owner/repo.git/nacho-intent", { session: "sess", owner: "owner", repo: "repo", endpoint: "nacho-intent" }],
]) {
  assert.deepEqual(parseGitPath(path), expected);
}
for (const bad of [
  "/git/v1/sess/owner/repo.git/info/refs/extra",
  "/git/v1/sess/owner/repo.git/info//refs",
  "/git/v1/sess/owner/../repo.git/info/refs",
  "/git/v1/sess/owner/repo%2f.git/info/refs",
  "/git/v1/account-v1/owner/repo.git/info/refs",
  "/git/v1/sess/owner/a/b.git/info/refs",
  "/git/v1/sess/owner/.git/info/refs",
  "/git/v1/sess/owner/repo.git",
]) {
  assert.ok(parseGitPath(bad).error, bad);
}
assert.deepEqual(parseGitQuery("?service=git-upload-pack", "info/refs"), { service: "git-upload-pack" });
assert.deepEqual(parseGitQuery("?service=git-receive-pack", "info/refs"), { service: "git-receive-pack" });
for (const bad of [
  ["?service=git-upload-pack&service=git-upload-pack", "info/refs"],
  ["?service=git-upload-pack&x=1", "info/refs"],
  ["?service=evil", "info/refs"],
  ["?service=git-upload-pack", "git-upload-pack"],
  ["?service=git-upload-pack", "git-receive-pack"],
]) {
  assert.ok(parseGitQuery(bad[0], bad[1]).error, bad.join(" "));
}

assert.equal(parseBasicCapability(basic).capability, CAP);
const ghBasic = "Basic " + Buffer.from("x-access-token:" + CAP).toString("base64");
assert.equal(parseBasicCapability(ghBasic).capability, CAP);
for (const header of [
  null,
  "Bearer ndev_abc",
  "Basic " + Buffer.from("nacho:ndev_abc").toString("base64"),
  "Basic " + Buffer.from("git:" + CAP).toString("base64"),
  "Basic !!!",
]) {
  assert.equal(parseBasicCapability(header).error, "unauthorized");
}
assert.equal(hasMethodOverride(new Headers({ "x-http-method": "DELETE" })), true);
assert.equal(hasMethodOverride(new Headers({ "x-other": "1" })), false);
assert.equal(safeGitProtocol(new Headers({ "git-protocol": "version=2" })), "version=2");
assert.equal(safeGitProtocol(new Headers({ "git-protocol": "version=2 bad" })), "");
assert.equal(validateContentType(new Headers({ "content-type": "application/x-git-upload-pack-request" }), "git-upload-pack"), true);
assert.equal(validateContentType(new Headers({ "content-type": "text/plain" }), "git-upload-pack"), false);
assert.equal(validPublicRequestOrigin(new URL("https://worker.example/git/v1/x/y/z")), true);
assert.equal(validPublicRequestOrigin(new URL("http://worker.example/git/v1/x/y/z")), false);
assert.equal(validPublicRequestOrigin(new URL("https://nacho.internal/git/v1/x/y/z")), false);
assert.equal(validPublicRequestOrigin(new URL("http://localhost:8787/git/v1/x/y/z")), true);

const valid = receiveBody();
for (let split = 1; split <= valid.length; split += 1) {
  const result = await parseWithChunkSize(valid, split);
  assert.ok(!result.error, `split ${split}: ${JSON.stringify(result.error)}`);
  assert.equal(result.probe, false);
  assert.equal(result.oldOid, OLD);
  assert.equal(result.newOid, NEW);
  assert.equal(result.refName, "refs/heads/main");
  assert.equal(result.branch, "main");
  assert.deepEqual(result.capabilities, ["report-status", "side-band-64k", "object-format=sha1", "agent=git/2.43"]);
  assert.deepEqual(Buffer.from(result.prefix), valid.subarray(0, valid.length - 7));
  const chunks = [];
  const reader = result.stream.getReader();
  for (;;) {
    const next = await reader.read();
    if (next.done) break;
    chunks.push(Buffer.from(next.value));
  }
  assert.deepEqual(Buffer.concat(chunks), valid);
}

const shallowBody = Buffer.concat([
  pkt("shallow " + OLD + "\n"),
  command(ZERO, NEW, "refs/heads/feature/x", " report-status\n"),
  flush(),
  Buffer.from("PACKdata"),
]);
for (const split of [1, 2, 3, 5, 7, 16, 64]) {
  const result = await parseWithChunkSize(shallowBody, split);
  assert.ok(!result.error, `shallow split ${split}`);
  assert.equal(result.oldOid, ZERO);
  assert.equal(result.branch, "feature/x");
}

for (const split of [1, 4]) {
  const probe = await parseWithChunkSize(Buffer.from("0000"), split);
  assert.equal(probe.probe, true);
  assert.equal(probe.error, undefined);
  const notProbe = await parseWithChunkSize(Buffer.from("0000PACK"), split);
  assert.ok(notProbe.error);
}

const invalidBodies = [
  ["0001", 400],
  ["zzzz", 400],
  [Buffer.concat([pkt("shallow not-an-oid\n"), command(OLD, NEW, "refs/heads/main"), flush(), Buffer.from("PACK")]), 400],
  [Buffer.concat([command(OLD, NEW, "refs/heads/main"), flush()]), 400],
  [Buffer.concat([command(ZERO, ZERO, "refs/heads/main"), flush(), Buffer.from("PACK")]), 400],
  [Buffer.concat([command(OLD, OLD, "refs/heads/main"), flush(), Buffer.from("PACK")]), 400],
  [Buffer.concat([command(OLD, NEW, "refs/heads/main", "push-options"), flush(), Buffer.from("PACK")]), 400],
  [Buffer.concat([command(OLD, NEW, "refs/heads/main", "push-cert=abc"), flush(), Buffer.from("PACK")]), 400],
  [Buffer.concat([pkt(`${OLD} ${NEW} refs/heads/main`), flush(), Buffer.from("PACK")]), 400],
  [Buffer.concat([pkt(`${OLD} ${NEW} refs/heads/main\0report-status`), pkt(`${OLD} ${NEW} refs/heads/other\0report-status`), flush(), Buffer.from("PACK")]), 400],
  [Buffer.concat([pkt(`${OLD} ${NEW} refs/heads/main\0report-status\npush-options`), flush(), Buffer.from("PACK")]), 400],
  [Buffer.concat([command(OLD, NEW, "refs/heads/main"), Buffer.from("PACK")]), 400],
  [Buffer.concat([command(OLD, NEW, "refs/heads/bad..name"), flush(), Buffer.from("PACK")]), 400],
];
for (const [body, status] of invalidBodies) {
  const result = await parseWithChunkSize(Buffer.from(body), 3);
  assert.ok(result.error, "expected parse error");
  assert.equal(result.error.status, status);
}

for (const [body, refName, oldOid, newOid, branch] of [
  [Buffer.concat([command(OLD, NEW, "refs/tags/v1"), flush(), Buffer.from("PACK")]), "refs/tags/v1", OLD, NEW, null],
  [Buffer.concat([command(OLD, ZERO, "refs/heads/main"), flush(), Buffer.from("PACK")]), "refs/heads/main", OLD, ZERO, "main"],
]) {
  const result = await parseWithChunkSize(body, 3);
  assert.ok(!result.error, JSON.stringify(result.error));
  assert.equal(result.refName, refName);
  assert.equal(result.oldOid, oldOid);
  assert.equal(result.newOid, newOid);
  assert.equal(result.branch, branch);
}

const multiBody = Buffer.concat([
  command(OLD, NEW, "refs/heads/main"),
  pkt(`${OLD} ${NEW} refs/tags/v1`),
  flush(),
  Buffer.from("PACKmulti"),
]);
const multiParsed = await parseWithChunkSize(multiBody, 5);
assert.ok(!multiParsed.error, JSON.stringify(multiParsed.error));
assert.equal(multiParsed.commands.length, 2);
assert.equal(multiParsed.commands[1].refName, "refs/tags/v1");

const deleteOnly = Buffer.concat([command(OLD, ZERO, "refs/heads/main"), flush()]);
const deleteParsed = await parseWithChunkSize(deleteOnly, 3);
assert.ok(!deleteParsed.error, JSON.stringify(deleteParsed.error));
assert.equal(deleteParsed.newOid, ZERO);
assert.deepEqual(Buffer.from(deleteParsed.prefix), deleteOnly);

const oversized = Buffer.concat([pkt("shallow " + OLD + "\n".repeat(1))]);
let large = Buffer.alloc(0);
for (let i = 0; i < 80; i += 1) large = Buffer.concat([large, pkt("shallow " + OLD + "\n")]);
const tooMany = await parseWithChunkSize(large, 17);
assert.ok(tooMany.error);

function makeEnv(sessionId, handler) {
  const ns = {
    idFromName(name) { return { toString: () => name }; },
    idFromString(value) {
      if (value !== sessionId) throw new Error("bad id");
      return { toString: () => value };
    },
    get(id) {
      return { fetch: (request) => handler(new URL(request.url).pathname, request) };
    },
  };
  return { NACHO_SESSION: ns };
}

async function withFetch(handler, work) {
  const original = globalThis.fetch;
  globalThis.fetch = handler;
  try {
    return await work();
  } finally {
    globalThis.fetch = original;
  }
}

function gitRequest(path, options = {}) {
  return new Request("https://worker.example" + path, {
    method: options.method ?? "GET",
    headers: {
      authorization: basic,
      cookie: "secret=1",
      "x-nacho-device-id": "forged",
      ...(options.headers || {}),
    },
    body: options.body,
    duplex: options.body ? "half" : undefined,
  });
}

const SESSION_ID = "abc123";
const env = makeEnv(SESSION_ID, async (path, request) => {
  const body = await request.json();
  assert.equal(request.headers.get("x-nacho-internal"), "1");
  assert.equal(request.headers.get("authorization"), null);
  if (path === "/internal/git/authorize") {
    return Response.json({
      ok: true, owner: "octocat", repo: "demo", anonymous: false,
      authorization: "Basic " + Buffer.from("x-access-token:secret").toString("base64"),
    });
  }
  if (path === "/internal/git/claim") {
    assert.equal(body.ref_name, "refs/heads/main");
    assert.equal(body.old_oid, OLD);
    assert.equal(body.new_oid, NEW);
    return Response.json({
      ok: true, permit_id: "gitp_1", owner: "octocat", repo: "demo", anonymous: false,
      authorization: "Basic " + Buffer.from("x-access-token:secret").toString("base64"),
    });
  }
  if (path === "/internal/git/intent") {
    return Response.json({ ok: true, status: "armed", permit_id: "gitp_1" });
  }
  return new Response(JSON.stringify({ error: "not_found" }), { status: 404 });
});

const upstreamCalls = [];
const upstreamResponse = () => new Response(Buffer.from("001e# service=git-upload-pack\n0000"), {
  status: 200,
  headers: {
    "content-type": "application/x-git-upload-pack-advertisement",
    "set-cookie": "leak=1",
    "www-authenticate": "Basic realm=github",
    "location": "https://evil.example/",
  },
});
await withFetch(async (url, init) => {
  upstreamCalls.push({ url: String(url), init });
  return upstreamResponse();
}, async () => {
  const response = await handleGitProxy(
    gitRequest(`/git/v1/${SESSION_ID}/octocat/demo.git/info/refs?service=git-upload-pack`),
    env,
  );
  assert.equal(response.status, 200);
  assert.equal(response.headers.get("cache-control"), "private, no-store");
  assert.equal(response.headers.get("set-cookie"), null);
  assert.equal(response.headers.get("www-authenticate"), null);
  assert.equal(response.headers.get("location"), null);
  assert.equal(upstreamCalls.length, 1);
  assert.equal(upstreamCalls[0].url, "https://github.com/octocat/demo.git/info/refs?service=git-upload-pack");
  assert.equal(upstreamCalls[0].init.headers.get("authorization"), "Basic " + Buffer.from("x-access-token:secret").toString("base64"));
  assert.equal(upstreamCalls[0].init.headers.get("cookie"), null);
  assert.equal(upstreamCalls[0].init.headers.get("x-nacho-device-id"), null);
  assert.equal(upstreamCalls[0].init.redirect, "manual");
});

const attempts = [];
await withFetch(async (_, init) => {
  attempts.push(init);
  assert.equal(await new Response(init.body).text(), "0000");
  if (attempts.length < 3) return new Response(null,{status: 523});
  return new Response("0000", {headers:{"content-type":"application/x-git-upload-pack-result"}});
}, async () => {
  const response = await handleGitProxy(gitRequest(`/git/v1/${SESSION_ID}/octocat/demo.git/git-upload-pack`, {
    method:"POST", headers:{"content-type":"application/x-git-upload-pack-request","content-length":"4"}, body:"0000",
  }), env);
  assert.equal(response.status,200);
  assert.equal(attempts.length,3);
  assert.notEqual(attempts[0].headers,attempts[1].headers);
  assert.notEqual(attempts[0].body,attempts[1].body);
});

for (const [status, expected] of [[302, 502], [401, 403], [403, 403], [404, 403], [500, 502]]) {
  await withFetch(async () => new Response("nope", { status, headers: { "www-authenticate": "Basic", "location": "https://evil" } }), async () => {
    const response = await handleGitProxy(
      gitRequest(`/git/v1/${SESSION_ID}/octocat/demo.git/info/refs?service=git-upload-pack`),
      env,
    );
    assert.equal(response.status, expected);
    assert.equal(response.headers.get("www-authenticate"), null);
    assert.equal((await response.text()).includes("secret"), false);
  });
}

const noAuth = await handleGitProxy(
  new Request(`https://worker.example/git/v1/${SESSION_ID}/octocat/demo.git/info/refs?service=git-upload-pack`),
  env,
);
assert.equal(noAuth.status, 401);
assert.equal(noAuth.headers.get("www-authenticate"), 'Basic realm="Nacho Git"');

const badOrigin = await handleGitProxy(
  new Request(`http://worker.example/git/v1/${SESSION_ID}/octocat/demo.git/info/refs?service=git-upload-pack`, {
    headers: { authorization: basic },
  }),
  env,
);
assert.equal(badOrigin.status, 403);

let protectedCalls = 0;
const protectedUpper = await handleGitProxy(
  gitRequest("/git/v1/ACCOUNT-V1/octocat/demo.git/info/refs?service=git-upload-pack"),
  makeEnv("never", async () => {
    protectedCalls += 1;
    return new Response(null, { status: 500 });
  }),
);
assert.equal(protectedUpper.status, 403);
assert.equal(protectedCalls, 0);

const methodOverride = await handleGitProxy(
  gitRequest(`/git/v1/${SESSION_ID}/octocat/demo.git/info/refs?service=git-upload-pack`, {
    headers: { "x-http-method": "POST" },
  }),
  env,
);
assert.equal(methodOverride.status, 400);

let probeCalls = 0;
const probeEnv = makeEnv(SESSION_ID, async () => {
  probeCalls += 1;
  return new Response(null, { status: 500 });
});
await withFetch(async () => {
  throw new Error("upstream must not be called for probe");
}, async () => {
  const probe = await handleGitProxy(
    gitRequest(`/git/v1/${SESSION_ID}/octocat/demo.git/git-receive-pack`, {
      method: "POST",
      headers: { "content-type": "application/x-git-receive-pack-request" },
      body: streamFromChunks([Buffer.from("00"), Buffer.from("00")]),
    }),
    probeEnv,
  );
  assert.equal(probe.status, 200);
  assert.equal(await probe.text(), "");
  assert.equal(probeCalls, 0);
});

const received = receiveBody(command(OLD, NEW, "refs/heads/main"), Buffer.from("PACKlargepayload"));
const receiveChunks = [];
for (let offset = 0; offset < received.length; offset += 2) receiveChunks.push(received.subarray(offset, offset + 2));
let forwardedBody = null;
await withFetch(async (url, init) => {
  assert.match(String(url), /^https:\/\/github\.com\/octocat\/demo\.git\/git-receive-pack$/);
  assert.equal(init.headers.get("content-type"), "application/x-git-receive-pack-request");
  assert.equal(init.headers.get("authorization"), "Basic " + Buffer.from("x-access-token:secret").toString("base64"));
  const reader = init.body.getReader();
  const chunks = [];
  for (;;) {
    const next = await reader.read();
    if (next.done) break;
    chunks.push(Buffer.from(next.value));
  }
  forwardedBody = Buffer.concat(chunks);
  return new Response("0000", {
    status: 200,
    headers: { "content-type": "application/x-git-receive-pack-result" },
  });
}, async () => {
  const response = await handleGitProxy(
    gitRequest(`/git/v1/${SESSION_ID}/octocat/demo.git/git-receive-pack`, {
      method: "POST",
      headers: {
        "content-type": "application/x-git-receive-pack-request",
        "content-length": String(received.length),
      },
      body: streamFromChunks(receiveChunks),
    }),
    env,
  );
  assert.equal(response.status, 200);
  assert.equal(response.headers.get("cache-control"), "private, no-store");
});
assert.deepEqual(forwardedBody, received);

let pushes = 0;
await withFetch(async () => {
  pushes++;
  return new Response(null, {status:503});
}, async () => {
  const response=await handleGitProxy(gitRequest(`/git/v1/${SESSION_ID}/octocat/demo.git/git-receive-pack`, {
    method:"POST", headers:{"content-type":"application/x-git-receive-pack-request"},body:streamFromChunks(receiveChunks),
  }), env);
  assert.equal(response.status,502);
  assert.equal(pushes,1);
});

const intentResponse = await withFetch(async () => {
  throw new Error("intent must not call upstream");
}, async () => handleGitProxy(
  gitRequest(`/git/v1/${SESSION_ID}/octocat/demo.git/nacho-intent`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({
      branch: "main", ref_name: "refs/heads/main", old_oid: OLD, new_oid: NEW,
      commits: [{ oid: NEW, raw_commit_base64: "dHJlZQ==" }], shallow: false,
    }),
  }),
  env,
));
assert.equal(intentResponse.status, 200);
assert.equal((await intentResponse.json()).status, "armed");

console.log("git_proxy tests passed");
