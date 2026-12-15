import assert from "node:assert/strict";
import { createHash, randomUUID } from "node:crypto";
import { setTimeout as delay } from "node:timers/promises";

async function r2Proof(mf, call, device_name) {
  const bucket = await mf.getR2Bucket("NACHO_STORAGE");
  const proof = { device_name, challenge_id: randomUUID(), nonce: randomUUID() };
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

export async function enrollDevice(mf, config) {
  const response = await mf.dispatchFetch("http://localhost/sync/enroll", {
    method: "POST",
    body: JSON.stringify({ device_name: "test", bootstrap_token: config.env.NACHO_BOOTSTRAP_TOKEN.value }),
  });
  assert.equal(response.status, 200);
  return response.json();
}

async function rotateBootstrap(mf, options) {
  const token = randomUUID();
  options.workers[0].config.env.NACHO_BOOTSTRAP_TOKEN.value = token;
  await mf.setOptions(options);
  return token;
}

export async function exerciseAccount(mf, options) {
  const { NACHO_BOOTSTRAP_TOKEN, NACHO_STORAGE: r2 } = options.workers[0].config.env;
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
  assert.equal((await call("/sync/enroll", null, {}, 400)).error, "invalid_request");
  const bootstrap = { device_name: "first", bootstrap_token: NACHO_BOOTSTRAP_TOKEN.value };
  if (r2) await call("/sync/enroll", null, bootstrap, 401);
  const proof = r2 ? await r2Proof(mf, call, "first") : bootstrap;
  const { device_token: token, device_id, summary } = await call("/sync/enroll", null, proof);
  assert.equal(summary.thread_count, 0);
  const ping = { jsonrpc: "2.0", id: 1, method: "ping" };
  await call("/sessions/test/mcp", null, ping, 401);
  assert.deepEqual((await call("/sessions/test/mcp", token, ping)).result, {});
  await call("/internal/auth/verify", token, {}, 404);
  await call("/internal/threads/upsert", token, {}, 404);
  await call("/internal/threads/heartbeat", token, {}, 404);
  await call("/sessions/watched/turn/stream", null, undefined, 401);
  await call("/sessions/account-v1/status", token, undefined, 404);
  await call("/sync/enroll", null, proof, 401);
  const { capabilities } = await call("/health", token);
  for (const name of ["account_watch_v1", "turn_watch_v1"]) assert.ok(capabilities.includes(name));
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
  const second = r2
    ? await r2Proof(mf, call, "second")
    : { device_name: "second", bootstrap_token: await rotateBootstrap(mf, options) };
  const other = await call("/sync/enroll", null, second);
  assert.notEqual(other.device_id, device_id);
  await call("/sync/enroll", null, second, 401);
  const snapshot = await call("/sync/changes?after_rev=0", other.device_token);
  assert.equal(snapshot.threads[0].title, "Coffee");
  assert.equal(snapshot.config_items[0].updated_by, device_id);
  const { devices } = await call("/sync/devices", token);
  assert.equal(devices.find(device => device.current).device_id, device_id);
  assert.ok(devices.every(device => !("token_hash" in device)));
  await call("/sync/watch", token, undefined, 426);
  const sender = await watch(mf, token, snapshot.rev);
  const receiver = await watch(mf, other.device_token, snapshot.rev);
  try {
    const { rev } = await call("/sync/push", token, { config_items: batch.config_items });
    assert.deepEqual(await receiver.next(), { type: "changed", rev });
    sender.socket.send("ping");
    assert.equal(await sender.next(), "pong");
    const stale = { ...batch.config_items[0], updated_at_ms: 0 };
    assert.deepEqual(await call("/sync/push", token, { config_items: [stale] }), {
      rev, applied_config: 0, applied_threads: 0,
    });
    receiver.socket.send("ping");
    assert.equal(await receiver.next(), "pong");
    const incremental = await call("/sync/changes?after_rev=2", other.device_token);
    assert.equal(incremental.summary, undefined);
    assert.deepEqual(incremental.active_sessions, []);
    await call("/sessions/start-stop/turn", token, {
      session_id: "start-stop", prompt: "Quick turn", step_budget: 0,
      model_config: { provider: "mock", model: "mock" },
    });
    for (const peer of [sender, receiver]) {
      let before = rev;
      for (const running of [true, false]) {
        const update = await peer.next();
        assert.equal(update.type, "changed");
        assert.equal(update.session_id, "start-stop");
        assert.equal(update.running, running);
        assert.ok(update.rev > before);
        before = update.rev;
      }
    }
    await exerciseIndex(call, token);
    for (const peer of [sender, receiver]) {
      const update = await peer.next();
      assert.equal(update.type, "changed");
      assert.equal(update.session_id, "indexed");
      assert.ok(update.rev > rev);
    }
    await call("/sync/devices/revoke", other.device_token, { device_id });
    const closed = await bounded(sender.closed);
    assert.equal(closed.code, 4001);
    assert.equal(closed.reason, "device_revoked");
    await upgrade(mf, token, 401);
  } finally {
    sender.socket.close();
    receiver.socket.close();
  }
  await call("/health", token, undefined, 401);
  await call("/health", other.device_token);
  return other.device_token;
}

async function bounded(promise) {
  const timeout = AbortSignal.timeout(10_000);
  return Promise.race([promise, new Promise((_, reject) => {
    timeout.addEventListener("abort", () => reject(timeout.reason), { once: true });
  })]);
}

async function upgrade(mf, token, expected) {
  const response = await mf.dispatchFetch("http://localhost/sync/watch?after_rev=1", {
    headers: { authorization: "Bearer " + token, upgrade: "websocket", "x-nacho-device-id": "forged" },
  });
  assert.equal(response.status, expected);
  return response.webSocket;
}

async function watch(mf, token, rev) {
  const socket = await upgrade(mf, token, 101);
  const messages = [];
  let wake;
  socket.addEventListener("message", ({ data }) => {
    messages.push(data === "pong" ? data : JSON.parse(data));
    wake?.();
  });
  const closed = new Promise(resolve => socket.addEventListener("close", resolve, { once: true }));
  const next = async () => {
    if (!messages.length) await bounded(new Promise(resolve => { wake = resolve; }));
    return messages.shift();
  };
  socket.accept();
  assert.deepEqual(await next(), { type: "hello", rev, active_sessions: [] });
  return { socket, next, closed };
}

function frames(text) {
  return text.split("\n").filter(line => line.startsWith("data: ")).map(line => JSON.parse(line.slice(6)));
}

export async function exerciseTurnWatch(mf, request, streams, options) {
  const bootstrap_token = await rotateBootstrap(mf, options);
  const enroll = await request("/sync/enroll", { device_name: "observer", bootstrap_token });
  const { device_token } = await enroll.json();
  assert.ok(device_token);
  const observe = path => mf.dispatchFetch("http://localhost" + path, {
    headers: { authorization: "Bearer " + device_token },
  });
  const session_id = "watched";
  const path = "/sessions/" + session_id + "/turn/stream";
  const idle = async () => assert.equal(await bounded((await observe(path)).text()), 'data: {"type":"idle"}\n\n');
  await idle();
  const input = { session_id, prompt: "Streaming test", model_config: { provider: "acp:codex", model: "codex" } };
  const turn = await request(path, input);
  assert.equal(turn.status, 200);
  const owner = turn.text();
  for (let i = 0; i < 200 && !streams.has(session_id); i++) await delay(10);
  const source = streams.get(session_id);
  if (!source) assert.fail(await bounded(owner));
  const changes = await (await observe("/sync/changes?after_rev=1")).json();
  assert.deepEqual(changes.active_sessions, [session_id]);
  assert.equal(changes.threads.find(t => t.session_id === session_id).title, input.prompt);
  const ns = await mf.getDurableObjectNamespace("NACHO_SESSION");
  const account = ns.get(ns.idFromName("account-v1"));
  const beat = await account.fetch("https://nacho.internal/internal/threads/heartbeat", {
    method: "POST", body: JSON.stringify({ session_id }),
  });
  assert.equal(beat.status, 200);
  const renewed = await (await observe("/sync/changes?after_rev=" + changes.rev)).json();
  assert.equal(renewed.rev, changes.rev);
  assert.deepEqual(renewed.active_sessions, [session_id]);
  const watcher = await observe(path);
  assert.equal(watcher.status, 200);
  assert.match(watcher.headers.get("content-type"), /^text\/event-stream/);
  const watched = watcher.text();
  for (const endpoint of ["turn/stream", "turn", "resume", "resume/stream"]) {
    const conflict = await request("/sessions/watched/" + endpoint, input);
    assert.equal(conflict.status, 409);
    assert.deepEqual(await conflict.json(), { error: "turn_busy" });
  }
  source.enqueue(Buffer.from('data: {"type":"delta","text":"finished"}\n\n'));
  source.enqueue(Buffer.from('data: {"type":"done","answer":"finished","external_session_id":"retained"}\n\n'));
  source.close();
  const [live, original] = (await bounded(Promise.all([watched, owner]))).map(frames);
  assert.equal(live[0].type, "snapshot");
  assert.ok(live[0].seq > 0);
  assert.ok(live.some(frame => frame.type === "delta" && frame.delta === "finished"));
  assert.equal(live.at(-1).type, "done");
  assert.deepEqual(live.at(-1), original.at(-1));
  await idle();
  for (let i = 0; i < 100; i++) {
    const result = await (await observe("/sync/changes?after_rev=" + changes.rev)).json();
    if (!result.active_sessions.length && result.rev > changes.rev) return;
    await delay(10);
  }
  assert.fail("Completed turn still active");
}
