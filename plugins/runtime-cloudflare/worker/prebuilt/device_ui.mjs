import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { setTimeout as delay } from "node:timers/promises";

const path = "/ui/device";
const first = "ui-first";
const second = "ui-second";
const android = { os: "android", form_factor: "mobile", input: "touch", viewport: "compact" };

export function deviceModel() {
  const key = randomUUID();
  const calls = [];
  let live;
  function delta(content) {
    const frame = { choices: [{ index: 0, delta: { content } }] };
    live.enqueue(Buffer.from("data: " + JSON.stringify(frame) + "\n\n"));
  }
  return {
    origin: "https://device-model.invalid", key, calls, delta,
    finish() { live?.close(); },
    async fetch(request) {
      if (request.url !== this.origin + "/v1/chat/completions" ||
          request.headers.get("authorization") !== "Bearer " + key) {
        return new Response(null, { status: 403 });
      }
      const body = await request.json();
      calls.push(body);
      if (body.stream && body.messages.at(-1).content === "Keep working") {
        const stream = new ReadableStream({
          start(controller) {
            live = controller;
            delta("Live draft");
          },
          cancel() { live = undefined; },
        });
        return new Response(stream, { headers: { "content-type": "text/event-stream" } });
      }
      const prompt = body.messages.at(-1).content;
      const content = typeof prompt === "string" ? "Reply: " + prompt : "Image received";
      const message = { role: "assistant", content };
      return Response.json({ choices: [{ message, finish_reason: "stop" }] });
    },
  };
}

async function eventually(description, check) {
  for (let attempt = 0; attempt < 100; attempt++) {
    const result = await check();
    if (result) return result;
    await delay(40);
  }
  assert.fail("Timed out: " + description);
}

function find(node, matches) {
  if (!node || typeof node !== "object") return;
  if (matches(node)) return node;
  for (const child of Object.values(node)) {
    const match = find(child, matches);
    if (match) return match;
  }
}

function control(page, action, predicate = () => true) {
  const node = find(page.root, value => value.action_id === action && value.service && "plugin_id" in value && predicate(value));
  assert.ok(node, "Missing plugin control: " + action);
  return node;
}

function composer(page) {
  return control(page, "send_prompt", node => node.type === "composer");
}

async function unchanged(device, version) {
  const update = await device.update(version);
  assert.equal(update.kind, "unchanged");
  assert.equal(update.version, version);
}

function thread(page, session_id) {
  return control(page, "select_session", node =>
    node.type === "clickable" && node.payload.session_id === session_id);
}

function action({ plugin_id, service, action_id, payload }, extra) {
  return { surface_id: "", plugin_id, service, action_id, payload: { ...payload, ...extra } };
}

function client(call, token, secrets, headers) {
  async function request(suffix, input, status) {
    const data = await call(path + suffix, token, input, status, headers);
    const text = JSON.stringify(data);
    assert.ok(!secrets.some(secret => text.includes(secret)), "Credential exposed by " + path + suffix);
    return data;
  }
  return {
    snapshot: () => request(""),
    update: version => request("/update?since=" + version),
    post: (input, status) => request("/action", input, status),
    async act(node, extra) {
      const result = await request("/action", action(node, extra));
      assert.equal(result.ok, true, node.service + "." + node.action_id);
      return result.data;
    },
  };
}

export async function rejectDeviceUi(call, token, device_id) {
  const headers = { "x-nacho-device-id": device_id, "x-nacho-ui-client": JSON.stringify(android) };
  await call(path, token, undefined, 401, headers);
  await call(path + "/update?since=1", token, undefined, 401, headers);
  await call(path + "/action", token, {
    surface_id: "", plugin_id: "nacho.ui.sidebar", service: "service.ui.sidebar",
    action_id: "new_thread", payload: {},
  }, 401, headers);
}

async function seed(call, token, model) {
  const config = {
    "cfg:openai": { api_key: model.key, base_url: model.origin + "/v1", connected: true },
    active: { provider_id: "openai", model: "gpt-4.1" },
  };
  await call("/sync/push", token, {
    config_items: Object.entries(config).map(([item_key, value]) => ({
      collection: "providers", item_key, value_json: JSON.stringify(value), updated_at_ms: Date.now(),
    })),
    threads: [{
      session_id: "ui-local", title: "Desktop only", runtime_id: "local", title_source: "manual",
      last_seq: 0, created_at_ms: 1, updated_at_ms: 1,
    }],
  });
  for (const [id, title, content] of [
    [first, "Train timetable", "Window seat"],
    [second, "Garden plans", "Plant tomatoes"],
  ]) {
    const session = (method, body) => call("/sessions/" + id + "/service/service.session/" + method, token, body);
    await session("create_session", { id });
    await session("append_event", { session_id: id, kind: "user_message", payload: { role: "user", content } });
    await session("set_title", { id, title, source: "manual" });
  }
  await eventually("account thread index", async () => {
    const { threads } = await call("/sync/changes?after_rev=0", token);
    assert.ok(threads.some(t => t.session_id === "ui-local" && t.runtime_id === "local"));
    return [first, second].every(id => threads.some(t => t.session_id === id && t.last_seq > 0));
  });
}

async function exerciseSelection(phone, peer, device_id) {
  const start = await phone.snapshot();
  assert.ok(Number.isSafeInteger(start.version) && start.version > 0);
  assert.ok(start.theme.canvas && start.theme.text);
  assert.ok(start.keybindings.some(k => k.plugin_id === "nacho.ui.sidebar" && k.action_id === "new_thread"));
  const train = thread(start, first);
  const garden = thread(start, second);
  assert.equal(train.plugin_id, "nacho.ui.sidebar");
  assert.equal(train.service, "service.ui.shell");
  assert.ok(JSON.stringify(train.children).includes("Train timetable"));
  assert.ok(JSON.stringify(garden.children).includes("Garden plans"));
  assert.ok(!JSON.stringify(start.root).includes("Desktop only"));
  await unchanged(phone, start.version);
  const rail = find(start.root, node => node.style?.compact_pane?.placement === "drawer");
  assert.ok(rail);
  const open = control(start, "open", node => node.service === "client.pane" && node.payload.key === rail.style.key);
  assert.ok(open.tooltip);
  assert.ok(find(rail, node => node.type === "dropdown" && node.icon === "ellipsis" &&
    node.items.some(item => item.action_id === "archive_session" && item.payload.session_id === first)));
  await phone.act(control(start, "set_view", node => node.payload.tab === "__index"));
  const index = await phone.snapshot();
  await phone.act(control(index, "set_view", node => node.type === "clickable" && node.payload.tab === "appearance"));
  const detail = await phone.snapshot();
  assert.ok(!JSON.stringify(detail.root).includes("Desktop only"));
  const mode = start.theme.mode === "dark" ? "light" : "dark";
  await phone.act(control(detail, "set_mode", node => node.payload.mode === mode));
  const themed = await phone.snapshot();
  assert.equal(themed.theme.mode, mode);
  assert.notEqual(themed.theme.canvas, start.theme.canvas);
  await phone.act(control(themed, "set_view", node => node.id === "settings-back"));
  const back = control(await phone.snapshot(), "back", node => node.id === "settings-back");
  await phone.act(back);
  await phone.act(train);
  const change = await phone.update(themed.version);
  assert.equal(change.kind, "snapshot");
  assert.ok(change.snapshot.version > themed.version);
  assert.ok(thread(change.snapshot, first).active);
  assert.ok(JSON.stringify(change.snapshot.root).includes("Window seat"));

  const untouched = await peer.snapshot();
  assert.equal(untouched.theme.mode, start.theme.mode);
  assert.equal(thread(untouched, first).active, false);
  await peer.act(thread(untouched, first));
  await phone.act(garden, { device_id });
  for (const session_id of ["missing-thread", "ui-local", "account-v1"]) {
    for (const target of [train, control(start, "archive_session")]) {
      const denied = await phone.post(action(target, { session_id }), 403);
      assert.equal(denied.error, "thread_unavailable");
    }
  }
  const switched = await phone.snapshot();
  assert.ok(thread(switched, second).active);
  assert.ok(JSON.stringify(switched.root).includes("Plant tomatoes"));
  assert.ok(!JSON.stringify(switched.root).includes("Window seat"));
  assert.ok(thread(await peer.snapshot(), first).active);
  return switched;
}

async function exerciseContext(asClient, phone, page, device_id) {
  const otherOs = asClient(JSON.stringify({ ...android, os: "ios" }));
  const changed = await otherOs.update(page.version);
  assert.equal(changed.kind, "snapshot", "OS changed at the same viewport");
  assert.ok(changed.snapshot.version > page.version);
  assert.ok(thread(changed.snapshot, second).active);
  const restored = await phone.update(changed.snapshot.version);
  assert.equal(restored.kind, "snapshot");
  assert.ok(restored.snapshot.version > changed.snapshot.version);
  assert.equal(restored.snapshot.theme.mode, page.theme.mode);
  const forged = JSON.stringify({ ...android, device_id });
  const oversized = JSON.stringify({ ...android, extra: "x".repeat(512) });
  assert.ok(thread(await asClient(forged).snapshot(), second).active);
  const invalid = await asClient("{").snapshot();
  assert.ok(thread(invalid, second).active);
  await unchanged(asClient(oversized), invalid.version);
}

async function exerciseApproval(phone, call, token) {
  const decisions = (method, input) =>
    call("/sessions/" + second + "/service/service.decisions/" + method, token, input);
  const { id } = await decisions("create", {
    request: {
      session_id: second, title: "Approve planting",
      kind: { kind: "approval", actions: [{ id: "accept", label: "Plant", style: "primary" }] },
    },
  });
  const button = await eventually("projected approval", async () => {
    const page = await phone.snapshot();
    return find(page.root, node => node.action_id === "resolve" && node.payload?.request_id === id);
  });
  assert.equal(button.service, "service.decisions");
  await phone.act(button);
  const { decisions: records } = await decisions("list", { session_id: second, include_resolved: true });
  const approved = records.find(record => record.id === id);
  assert.equal(approved.status, "resolved");
  assert.equal(approved.result.action_id, "accept");
  assert.equal((await phone.post(action(button))).ok, false);
}

function readyComposer(page) {
  assert.ok(thread(page, second).active);
  const send = composer(page);
  assert.equal(send.supports_attachments, true);
  assert.ok(JSON.stringify(page.root).includes("conv-send"));
  assert.ok(!JSON.stringify(page.root).includes("Connect a model"));
  return send;
}

async function exerciseInheritedModel(phone, peer, model, call, token) {
  await peer.act(thread(await peer.snapshot(), second));
  for (const [device, prompt] of [[phone, "Plan beds"], [peer, "Pick seeds"]]) {
    await device.act(readyComposer(await device.snapshot()), { fields: { prompt } });
    assert.ok(model.calls.some(body => body.model === "gpt-4.1" && body.messages.at(-1).content === prompt));
    for (const client of [phone, peer]) {
      const page = await eventually("reply on both devices", async () => {
        const current = await client.snapshot();
        return JSON.stringify(current.root).includes("Reply: " + prompt) && !composer(current).submit_bindings && current;
      });
      readyComposer(page);
    }
    const { threads } = await call("/sync/changes?after_rev=0", token);
    assert.ok(!threads.find(t => t.session_id === second).model_json);
  }
  await peer.act(thread(await peer.snapshot(), first));
}

async function exerciseSend(phone, page, model, events) {
  const initial = composer(page);
  assert.equal(initial.service, "service.ui.conversation");
  const stale = action(initial, { session_id: first, fields: { prompt: "Wrong thread" } });
  assert.equal((await phone.post(stale)).ok, false);
  assert.ok(!model.calls.some(body => JSON.stringify(body.messages).includes("Wrong thread")));
  await phone.act(control(page, "set_model", node => node.payload?.model === "gpt-4.1-mini"));
  const send = composer(await phone.snapshot());
  assert.equal(send.supports_attachments, true);
  const data_base64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
  const image = {
    id: "img", name: "leaf.png", mime_type: "image/png",
    size_bytes: Buffer.from(data_base64, "base64").length, data_base64,
  };
  await phone.act(send, { fields: { prompt: "Inspect leaf" }, images: [image] });
  assert.ok(model.calls.some(body => body.model === "gpt-4.1-mini" &&
    JSON.stringify(body.messages).includes("data:image/png;base64," + data_base64)));
  assert.ok((await events(second)).some(event => event.payload.content === "Image received"));
  assert.deepEqual((await events(first)).map(event => event.payload.content), ["Window seat"]);
}

async function exerciseRunning(phone, model, events) {
  const page = await eventually("idle composer after image turn", async () => {
    const current = await phone.snapshot();
    return JSON.stringify(current.root).includes("Image received") && !composer(current).submit_bindings && current;
  });
  const turn = phone.post(action(composer(page), { fields: { prompt: "Keep working" } }));
  async function useControls() {
    const running = await eventually("streaming device UI", async () => {
      const update = await phone.update(page.version);
      if (update.kind === "snapshot" && JSON.stringify(update.snapshot.root).includes("Live draft")) {
        return update.snapshot;
      }
    });
    model.delta(" continues");
    await eventually("next streaming update", async () => {
      const update = await phone.update(running.version);
      if (update.kind === "unchanged") return false;
      if (update.kind === "patch") {
        assert.equal(update.patch.base_version, running.version);
        assert.ok(update.patch.version > running.version);
        return JSON.stringify(update.patch.ops).includes("continues");
      }
      return JSON.stringify(update.snapshot.root).includes("Live draft continues");
    });
    assert.ok(JSON.stringify((await phone.snapshot()).root).includes("Live draft continues"));
    const steer = composer(running).submit_bindings.find(b => b.target.payload.followup_mode === "steer");
    assert.equal(steer.target.payload.session_id, second);
    const queued = await phone.act(steer.target, { fields: { prompt: "Add basil" } });
    assert.equal(queued.session_id, second);
    assert.ok(queued.items.some(item => item.mode === "steer" && item.content === "Add basil"));
    await phone.act(control(running, "stop_turn"));
  }
  await Promise.all([turn, useControls().finally(model.finish)]);
  assert.ok((await events(second)).some(event => event.kind === "cancelled"));
}

async function exerciseCreation(phone, peer, events, call, token) {
  await phone.act(control(await phone.snapshot(), "new_thread", node => node.id === "conv-new-thread"));
  await phone.act(composer(await phone.snapshot()), { fields: { prompt: "New garden thread" } });
  const createdPage = await phone.snapshot();
  const created = control(createdPage, "select_session", node => node.active);
  const id = created.payload.session_id;
  assert.ok(id.startsWith("thread-"));
  assert.ok((await events(id)).some(event => event.payload.content === "New garden thread"));
  const beforeArchive = await peer.snapshot();
  assert.equal(thread(beforeArchive, id).active, false);
  await phone.act(control(createdPage, "archive_session", node => node.payload.session_id === id));
  const { threads } = await call("/sync/changes?after_rev=0", token);
  assert.ok(threads.some(t => t.session_id === id && t.archived));
  for (const session_id of [second, id]) {
    const choice = JSON.parse(threads.find(t => t.session_id === session_id).model_json);
    assert.equal(choice.provider_id, "openai");
    assert.equal(choice.model, "gpt-4.1-mini");
    assert.ok(!("api_key" in choice));
  }
  const archived = await peer.update(beforeArchive.version);
  assert.equal(archived.kind, "snapshot");
  assert.ok(thread(archived.snapshot, first).active);
  assert.ok(!find(archived.snapshot.root, n => n.action_id === "select_session" && n.payload?.session_id === id));
}

async function exerciseImportedThread(phone, call, token) {
  const id = "ui-imported";
  const title = "Synced from desktop";
  await call("/sync/push", token, {
    threads: [{
      session_id: id, title, title_source: "manual", runtime_id: "cloudflare",
      last_seq: 0, created_at_ms: 42, updated_at_ms: Date.now(),
    }],
  });
  const page = await phone.snapshot();
  await phone.act(control(page, "archive_session", node => node.payload.session_id === id));
  const { session } = await call("/sessions/" + id + "/service/service.session/get_session", token, { id });
  assert.equal(session.title, title);
  assert.equal(session.archived, true);
  assert.deepEqual((await call("/sessions/" + id + "/events", token)).events, []);
  const { threads } = await call("/sync/changes?after_rev=0", token);
  assert.ok(threads.some(t => t.session_id === id && t.archived && t.title === title));
}

export async function exerciseDeviceUi(call, token, other, model) {
  await rejectDeviceUi(call, null, other.device_id);
  for (const endpoint of ["", "/session", "/live", "/model"]) {
    await call("/internal/device-ui" + endpoint, token, { device_id: other.device_id }, 404);
  }
  const secrets = [token, other.device_token, model.key, "ghp_cloud_token", "token_hash"];
  const asClient = header => client(call, token, secrets, {
    "x-nacho-device-id": other.device_id, "x-nacho-ui-client": header,
  });
  const phone = asClient(JSON.stringify(android));
  const peer = client(call, other.device_token, secrets);
  const events = async id => (await call("/sessions/" + id + "/events", token)).events;
  const empty = await phone.snapshot();
  assert.ok(!composer(empty).supports_attachments);
  await seed(call, token, model);
  const synced = await phone.update(empty.version);
  assert.equal(synced.kind, "snapshot");
  assert.equal(composer(synced.snapshot).supports_attachments, true);
  const page = await exerciseSelection(phone, peer, other.device_id);
  await exerciseContext(asClient, phone, page, other.device_id);
  await exerciseApproval(phone, call, token);
  await exerciseInheritedModel(phone, peer, model, call, token);
  await exerciseSend(phone, await phone.snapshot(), model, events);
  await exerciseRunning(phone, model, events);
  await exerciseCreation(phone, peer, events, call, other.device_token);
  await exerciseImportedThread(phone, call, other.device_token);
  console.log("Device UI: client context, isolation, approvals, inherited and explicit models, image turn, live controls and archive passed");
}
