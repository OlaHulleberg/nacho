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

const challengePath = "/sync/enroll/challenge";

async function issueChallenge(mf, call, token, r2) {
  const challenge_id = randomUUID();
  const nonce = randomUUID();
  const nonce_sha256 = createHash("sha256").update(nonce).digest("hex");
  const input = { challenge_id, nonce_sha256 };
  await call(challengePath, null, input, 401);
  await call(challengePath, token, { ...input, nonce }, 400);
  if (!r2) {
    assert.deepEqual(await call(challengePath, token, input, 409), { error: "no_r2" });
    return;
  }
  const start = Date.now();
  const result = await call(challengePath, token, input);
  const { expires_at_ms } = result;
  assert.deepEqual(result, { ok: true, expires_at_ms });
  assert.ok(expires_at_ms >= start + 299_000 && expires_at_ms <= Date.now() + 301_000);
  const bucket = await mf.getR2Bucket("NACHO_STORAGE");
  const object = await bucket.get("nacho/enroll/" + challenge_id);
  assert.deepEqual(await object.json(), { nonce_sha256, expires_at_ms });
  return { device_name: "second", challenge_id, nonce };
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

  const peer = (method, input) => call("/sessions/test/service/service.orchestration/" + method, token, input);
  const target = { thread_id: id };
  const before = await peer("read_thread", target);
  assert.equal(before.events[0].payload.content, "Lemonade");
  for (const archived of [false, true, true, false]) {
    const change = { ...target, archived };
    assert.deepEqual(await peer("set_thread_archived", change), change);
    const after = await peer("read_thread", target);
    assert.equal(after.session.archived, archived);
    assert.equal(after.running, false);
    assert.deepEqual(after.events, before.events);
    const { threads } = await peer("list_threads", { query: id });
    assert.equal(threads[0].session.archived, archived);
  }
  await session("delete_session", { id });
  await search(items => !items.length);
}

function approvalCheckpoint(id, callId, name, requestId) {
  return {
    session_id: id,
    turn_id: 1,
    step: 0,
    max_steps: 1,
    phase: { phase: "pending_approval", call_id: callId, request_id: requestId },
    messages: [{
      role: "assistant",
      content: "",
      images: [],
      tool_calls: [{ id: callId, name, arguments: "{}" }],
      tool_call_id: null,
    }],
    drop_on_compaction_indices: [],
    model_config: { provider: "mock", model: "mock-v1" },
  };
}

async function exerciseCloudSessionUi(call, token, other) {
  const id = "cloud-approvals";
  const session = (method, input) =>
    call("/sessions/" + id + "/service/service.session/" + method, token, input);
  const uiAction = (plugin, service, action_id, payload, auth = token) =>
    call("/sessions/" + id + "/ui/action", auth, {
      surface_id: "",
      plugin_id: plugin,
      service,
      action_id,
      payload,
    });
  const decisionRoot = async () => {
    const page = await call("/sync/decision-roots?limit=50", other);
    return page.roots.find(root => root.root_session_id === id);
  };
  await session("create_session", { id, title: "Cloud approvals" });
  const select = await uiAction("", "service.ui.shell", "select_session", { session_id: id });
  assert.equal(select.ok, true, JSON.stringify(select));
  await call("/sessions/" + id + "/service/service.github/configure", token, {
    token: "ghp_cloud_token",
    auth_mode: "token",
    api_base: null,
  }, 403);
  const initial = await call("/ui/integrations/github", token);
  assert.equal(initial.connected, false);
  assert.equal(initial.credential_generation, 0);
  assert.equal(initial.policy_revision, 0);
  assert.ok(!JSON.stringify(initial).includes("ghp_cloud_token"));
  const configured = await call("/ui/integrations/github", token, {
    action: "connect",
    payload: {
      token: "ghp_cloud_token",
      auth_mode: "token",
      expected_generation: initial.credential_generation,
      expected_policy_revision: initial.policy_revision,
    },
  });
  assert.equal(configured.connected, true, JSON.stringify(configured));
  assert.equal(configured.account, "cloudcat");
  assert.equal(configured.credential_generation, 1);
  assert.ok(!JSON.stringify(configured).includes("ghp_cloud_token"));
  const proxy = {
    integration: "github", action: "api-request",
    payload: {
      method: "GET", relative_path: "/user",
      expected_generation: configured.credential_generation,
      expected_policy_revision: configured.policy_revision,
    },
  };
  await call("/ui/integrations/github", null, proxy, 401);
  const response = await call("/ui/integrations/github", token, proxy);
  assert.equal(response.status, 200);
  assert.equal(JSON.parse(response.body).login, "cloudcat");
  assert.ok(!JSON.stringify(response).includes("ghp_cloud_token"));
  const staleConnect = await call("/ui/integrations/github", token, {
    action: "connect",
    payload: {
      token: "ghp_cloud_token",
      auth_mode: "token",
      expected_generation: 0,
      expected_policy_revision: 0,
    },
  }, 409);
  assert.equal(staleConnect.error, "conflict");
  const blockedWrite = await call("/sessions/" + id + "/service/service.storage/kv_get", token, {
    namespace: "github",
    key: "config",
  }, 403);
  assert.equal(blockedWrite.error, "use_pool_management");
  const policy = await uiAction("nacho.github", "service.github", "set_write_policy", {
    policy: "ask",
  });
  assert.equal(policy.ok, true, JSON.stringify(policy));
  await call("/ui/integrations/github", token, proxy, 409);
  const state = await call("/sessions/" + id + "/service/service.github/write_state", token, {});
  assert.equal(state.write_policy, "ask");
  const settings = await call("/sessions/" + id + "/service/service.github/render_ui", token, {
    slot: "settings:github",
  });
  const settingsText = JSON.stringify(settings);
  assert.ok(settingsText.includes("Connected as cloudcat"), settingsText);
  assert.ok(settingsText.includes("Ask before writing"), settingsText);
  const toolDefs = await call("/sessions/" + id + "/service/service.tools/list_defs", token, {});
  assert.ok(Array.isArray(toolDefs.tools), JSON.stringify(toolDefs));
  assert.ok(
    toolDefs.tools.every(tool => !String(tool.name).startsWith("github_")),
    JSON.stringify(toolDefs.tools.map(tool => tool.name)),
  );
  const ask = await call("/sessions/" + id + "/service/service.tools/invoke", token, {
    session_id: id,
    tool_name: "ask_user",
    arguments: {
      title: "Cloud release",
      summary: "Pick a target",
      steps: [{
        id: "scope",
        title: "Which platform?",
        input: {
          type: "single_choice",
          options: [{ id: "linux", label: "Linux" }, { id: "mac", label: "macOS" }],
        },
      }],
    },
    invocation: { turn_id: 1, call_id: "call-cloud-ask", external: false },
  });
  assert.ok(ask.pending && ask.pending.request_id, JSON.stringify(ask));
  const request_id = ask.pending.request_id;
  const listed = await call("/sessions/" + id + "/service/service.decisions/list", token, {
    session_id: id,
    include_resolved: false,
  });
  assert.equal(listed.decisions.length, 1);
  const pendingRoot = await decisionRoot();
  assert.ok(pendingRoot, "missing decision root index");
  assert.equal(pendingRoot.has_pending, true);
  assert.ok(pendingRoot.revision > 0);
  const snapshot = await call("/sessions/" + id + "/ui", token);
  const snapshotText = JSON.stringify(snapshot);
  assert.ok(snapshotText.includes("Cloud release"), snapshotText);
  assert.ok(snapshotText.includes("decision-pending-" + request_id), snapshotText);
  await session("save_checkpoint", {
    session_id: id,
    checkpoint: approvalCheckpoint(id, "call-cloud-ask", "ask_user", request_id),
  });
  const secondDeviceList = await call("/sessions/" + id + "/service/service.decisions/list", other, {
    session_id: id,
    include_resolved: false,
  });
  assert.equal(secondDeviceList.decisions.length, 1);
  assert.equal(secondDeviceList.decisions[0].id, request_id);
  assert.equal(secondDeviceList.decisions[0].request.handler.service, undefined);
  const resolved = await uiAction("nacho.decisions", "service.decisions", "resolve", {
    request_id,
    answers: [{ step_id: "scope", selected: ["linux"], text: null }],
  }, other);
  assert.equal(resolved.ok, true, JSON.stringify(resolved));
  assert.equal(resolved.data.status, "resolved");
  const after = await call("/sessions/" + id + "/service/service.decisions/list", token, {
    session_id: id,
    include_resolved: true,
  });
  const askRecord = after.decisions.find(record => record.id === request_id);
  assert.equal(askRecord.status, "resolved");
  const stale = await uiAction("nacho.decisions", "service.decisions", "resolve", {
    request_id,
    answers: [{ step_id: "scope", selected: ["mac"], text: null }],
  });
  assert.equal(stale.ok, false, JSON.stringify(stale));
  const finalRoot = await decisionRoot();
  assert.equal(finalRoot.has_pending, false);
  assert.ok(finalRoot.revision >= pendingRoot.revision);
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
  const call = async (path, auth, input, status = 200, extraHeaders) => {
    const headers = { "x-nacho-device-id": "forged", ...extraHeaders };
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
  for (const name of [
    "pairing_challenge_v1", "account_watch_v1", "turn_watch_v1", "git_smart_http_v1",
    "cloud_decisions_v1", "integration_settings_v1",
  ]) assert.ok(capabilities.includes(name), name);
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
  const second = await issueChallenge(mf, call, token, r2)
    ?? { device_name: "second", bootstrap_token: await rotateBootstrap(mf, options) };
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
        let update = await peer.next();
        while (update.type === "pool_changed") update = await peer.next();
        assert.equal(update.type, "changed");
        assert.equal(update.session_id, "start-stop");
        assert.equal(update.running, running);
        assert.ok(update.rev > before);
        before = update.rev;
      }
    }
    await exerciseIndex(call, token);
    await exerciseCloudSessionUi(call, token, other.device_token);
    for (const peer of [sender, receiver]) {
      let update = await peer.next();
      while (update.type === "decisions_changed" || update.type === "pool_changed") update = await peer.next();
      assert.equal(update.type, "changed");
      assert.equal(update.session_id, "indexed");
      assert.ok(update.rev > rev);
    }
    await call("/sync/devices/revoke", other.device_token, { device_id });
    const closed = await bounded(sender.closed);
    assert.equal(closed.code, 4001);
    assert.equal(closed.reason, "device_revoked");
    await call(challengePath, token, { challenge_id: randomUUID(), nonce_sha256: "a".repeat(64) }, 401);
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
  const idle = async () => {
    const events = frames(await bounded((await observe(path)).text()));
    assert.deepEqual(events, [
      { type: "followups", session_id, state: { session_id, items: [], paused: false, rev: 0 } },
      { type: "idle" },
    ]);
  };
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
