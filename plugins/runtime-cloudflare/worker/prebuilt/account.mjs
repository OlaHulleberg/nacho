import assert from "node:assert/strict";
import { createHash, randomUUID } from "node:crypto";
import { setTimeout as delay } from "node:timers/promises";

async function r2Proof(mf, call) {
  const bucket = await mf.getR2Bucket("NACHO_STORAGE");
  const proof = { device_name: "first", challenge_id: randomUUID(), nonce: randomUUID() };
  const key = "nacho/enroll/" + proof.challenge_id;
  const challenge = JSON.stringify({
    nonce_sha256: createHash("sha256").update(proof.nonce).digest("hex"),
    expires_at_ms: Date.now() + 60_000,
  });
  await bucket.put(key, challenge);
  await call("/sync/enroll", null, { ...proof, nonce: "wrong" }, 401);
  assert.equal(await bucket.get(key), null);
  await bucket.put(key, challenge);
  return proof;
}

async function exerciseIndex(call, token) {
  const id = "indexed";
  const session = (method, input) => call("/sessions/indexed/service/service.session/" + method, token, input);
  const search = async (predicate) => {
    for (let attempt = 0; attempt < 50; attempt++) {
      const { items } = await call("/sync/search?q=lemonade", token);
      if (predicate(items)) return;
      await delay(20);
    }
    assert.fail("Session index did not converge");
  };
  await session("create_session", { id, title: "First" });
  await session("append_event", { session_id: id, kind: "user_message", payload: { content: "Lemonade" } });
  await session("set_title", { id, title: "Soda", source: "manual" });
  await session("set_archived", { id, archived: true });
  await search(items => items[0]?.title === "Soda" && items[0].archived);
  await session("delete_session", { id });
  await search(items => !items.length);
}

export async function exerciseAccount(mf, legacy, bootstrap_token, r2) {
  const call = async (path, auth, input, status = 200) => {
    const headers = { "x-nacho-device-id": "forged" };
    if (auth) headers.authorization = "Bearer " + auth;
    const response = await mf.dispatchFetch("http://localhost" + path, {
      headers, method: input ? "POST" : "GET", body: JSON.stringify(input),
    });
    assert.equal(response.status, status, path);
    return response.json();
  };
  await call("/sync/changes", null, undefined, 401);
  await call("/internal/auth/verify", legacy, {}, 404);
  await call("/internal/threads/upsert", legacy, {}, 404);
  await call("/sessions/account-v1/status", legacy, undefined, 404);
  const bootstrap = { device_name: "first", bootstrap_token };
  if (r2) await call("/sync/enroll", null, bootstrap, 401);
  const proof = r2 ? await r2Proof(mf, call) : bootstrap;
  const { device_token: token, device_id, summary } = await call("/sync/enroll", null, proof);
  assert.equal(summary.thread_count, 0);
  await call("/sync/enroll", null, proof, 401);
  await call("/health", token);
  const batch = {
    config_items: [{ collection: "test", item_key: "a", value_json: "true", updated_at_ms: 1 }],
    threads: [{
      session_id: "a", title: "Coffee", title_source: "manual", runtime_id: "cloudflare",
      last_seq: 1, created_at_ms: 1, updated_at_ms: 1,
    }],
  };
  assert.equal((await call("/sync/push", token, batch, 409)).error, "hydrate_required");
  await call("/sync/changes?after_rev=0", token);
  assert.equal((await call("/sync/push", token, batch)).rev, 2);
  assert.equal((await call("/sync/search?q=coffee", token)).items.length, 1);
  const { pair_code } = await call("/sync/pair-code", token, {});
  const second = { device_name: "second", pair_code };
  const other = await call("/sync/enroll", null, second);
  await call("/sync/enroll", null, second, 401);
  const snapshot = await call("/sync/changes?after_rev=0", other.device_token);
  assert.equal(snapshot.threads[0].title, "Coffee");
  assert.equal(snapshot.config_items[0].updated_by, device_id);
  const { devices } = await call("/sync/devices", token);
  assert.equal(devices.find(device => device.current).device_id, device_id);
  assert.ok(devices.every(device => !("token_hash" in device)));
  await exerciseIndex(call, token);
  await call("/sync/devices/revoke", legacy, { device_id });
  await call("/health", token, undefined, 401);
  await call("/health", other.device_token);
}
