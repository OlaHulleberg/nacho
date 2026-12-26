import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import test from "node:test";
import { handleGhProxy } from "../gh_proxy.mjs";

const binary = "application/octet-stream";
const githubJson = "application/vnd.github+json";
const diff = "application/vnd.github.v3.diff";

async function proxy(value, accept = binary, method = "GET", status = 200) {
  let sent;
  const env = {
    NACHO_SESSION: {
      idFromName: name => name,
      idFromString: id => id,
      get: () => ({
        async fetch(request) {
          sent = await request.json();
          return Response.json(value, { status });
        },
      }),
    },
  };
  const headers = new Headers({ authorization: "Bearer ngit1_" + "a".repeat(64) });
  if (accept !== null) headers.set("accept", accept);
  const path = accept === binary ? "releases/assets/42" : "pulls/42";
  const request = new Request("https://example.org/gh/v1/session/repos/a/b/" + path, { method, headers });
  const response = await handleGhProxy(request, env);
  assert.equal(sent.accept, accept?.trim() || githubJson);
  assert.equal(response.headers.get("cache-control"), "no-store");
  return response;
}

test("PR requests preserve JSON and diff negotiation and default to GitHub JSON", async () => {
  for (const accept of [githubJson, diff, null, " "]) {
    const body = accept === diff ? "diff --git a/file b/file\n" : '{"number":42}';
    const response = await proxy({ status: 200, body }, accept);
    assert.equal(await response.text(), body);
  }
});

test("binary and JSON release assets retain their SHA-256 digests", async () => {
  for (const [bytes, digest] of [
    [Buffer.from(Array.from({ length: 256 }, (_, i) => i)), "40aff2e9d2d8922e47afd4648e6967497158785fbd1da870e7110266bf944880"],
    [Buffer.from('{"version":"1.0"}\n'), "e4c5e2a41b2a136d0ee312fbb56f3a1c38608f21b72503435b8877d034ba8f9d"],
  ]) {
    const response = await proxy({ status: 200, body_base64: bytes.toString("base64") });
    const actual = Buffer.from(await response.arrayBuffer());
    assert.deepEqual(actual, bytes);
    assert.equal(createHash("sha256").update(actual).digest("hex"), digest);
  }
});

test("binary requests reject successful metadata but preserve JSON errors", async () => {
  const body = '{"id":42}';
  const response = await proxy({ status: 200, body }, "text/plain, Application/Octet-Stream; q=1");
  assert.equal(response.status, 502);
  assert.equal((await response.json()).error, "github_binary_not_negotiated");
  const missing = await proxy({ status: 404, body });
  assert.equal(missing.status, 404);
  assert.equal(await missing.text(), body);
});

test("session download errors preserve their codes", async () => {
  for (const error of ["github_binary_not_negotiated", "github_asset_download_failed"]) {
    const response = await proxy({ error }, binary, "GET", 502);
    assert.equal(response.status, 502);
    assert.equal((await response.json()).error, error);
  }
});

test("empty base64 is valid but malformed data fails", async () => {
  const empty = await proxy({ status: 200, body_base64: "" });
  assert.equal(empty.status, 200);
  assert.equal((await empty.arrayBuffer()).byteLength, 0);
  for (const body_base64 of ["AAAA!", "YQ", "A==="]) {
    const response = await proxy({ status: 200, body_base64 });
    assert.equal(response.status, 502);
    assert.equal((await response.json()).error, "git_authority_unavailable");
  }
});

test("HEAD and bodyless statuses bypass binary negotiation", async () => {
  for (const status of [200, 204, 205, 304]) {
    const response = await proxy({ status, body: "{}" }, binary, status === 200 ? "HEAD" : "GET");
    assert.equal(response.status, status);
    assert.equal(response.body, null);
  }
});
