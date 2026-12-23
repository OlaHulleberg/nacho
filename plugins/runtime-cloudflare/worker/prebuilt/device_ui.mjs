import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { setTimeout as delay } from "node:timers/promises";

const path = "/ui/device";
const first = "ui-first";
const second = "ui-second";

export function deviceModel() {
  const key = randomUUID();
  const calls = [];
  let live;
  return {
    origin: "https://device-model.invalid", key, calls,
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
            const delta = { choices: [{ index: 0, delta: { content: "Live draft" } }] };
            controller.enqueue(Buffer.from("data: " + JSON.stringify(delta) + "\n\n"));
          },
          cancel() { live = undefined; },
        });
        return new Response(stream, { headers: { "content-type": "text/event-stream" } });
      }
      const message = { role: "assistant", content: "Image received" };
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
  const node = find(page.root, value => value.action_id === action && value.service && predicate(value));
  assert.ok(node, "Missing plugin control: " + action);
  return node;
}

function composer(page) {
  return control(page, "send_prompt", node => node.type === "composer");
}

function thread(page, session_id) {
  return control(page, "select_session", node =>
    node.type === "clickable" && node.payload.session_id === session_id);
}

function action({ plugin_id, service, action_id, payload }, extra) {
  return { surface_id: "", plugin_id, service, action_id, payload: { ...payload, ...extra } };
}

function client(call, token, secrets) {
  async function request(suffix, input, status) {
    const data = await call(path + suffix, token, input, status);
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

export async function rejectDeviceUi(call, token) {
  await call(path, token, undefined, 401);
  await call(path + "/update?since=1", token, undefined, 401);
  await call(path + "/action", token, {
    surface_id: "", plugin_id: "nacho.ui.sidebar", service: "service.ui.sidebar",
    action_id: "new_thread", payload: {},
  }, 401);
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
  assert.deepEqual(await phone.update(start.version), { kind: "unchanged", version: start.version });
  const settings = start.keybindings.find(k => k.action_id === "set_view" && k.payload.tab === "appearance");
  await phone.act(settings);
  const mode = start.theme.mode === "dark" ? "light" : "dark";
  await phone.act(control(await phone.snapshot(), "set_mode", node => node.payload.mode === mode));
  const themed = await phone.snapshot();
  assert.equal(themed.theme.mode, mode);
  assert.notEqual(themed.theme.canvas, start.theme.canvas);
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
    const denied = await phone.post(action(train, { session_id }), 403);
    assert.equal(denied.error, "thread_unavailable");
  }
  const switched = await phone.snapshot();
  assert.ok(thread(switched, second).active);
  assert.ok(JSON.stringify(switched.root).includes("Plant tomatoes"));
  assert.ok(!JSON.stringify(switched.root).includes("Window seat"));
  assert.ok(thread(await peer.snapshot(), first).active);
  return switched;
}

async function exerciseApproval(phone, call, token) {
  const decisions = (method, input) => call("/sessions/" + second + "/service/service.decisions/" + method, token, input);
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
}

async function exerciseSend(phone, page, model, events) {
  const initial = composer(page);
  assert.equal(initial.service, "service.ui.conversation");
  const stale = action(initial, { session_id: first, fields: { prompt: "Wrong thread" } });
  assert.equal((await phone.post(stale)).ok, false);
  await phone.act(control(page, "set_model", node => node.payload?.model === "gpt-4.1-mini"));
  const send = composer(await phone.snapshot());
  assert.equal(send.supports_attachments, true);
  const data_base64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
  const image = { id: "img", name: "leaf.png", mime_type: "image/png",
    size_bytes: Buffer.from(data_base64, "base64").length, data_base64 };
  await phone.act(send, { fields: { prompt: "Inspect leaf" }, images: [image] });
  assert.ok(model.calls.some(body => body.model === "gpt-4.1-mini" &&
    JSON.stringify(body.messages).includes("data:image/png;base64," + data_base64)));
  assert.ok((await events(second)).some(event => event.payload.content === "Image received"));
  assert.deepEqual((await events(first)).map(event => event.payload.content), ["Window seat"]);
}

async function exerciseRunning(phone, model, events) {
  const page = await phone.snapshot();
  const turn = phone.post(action(composer(page), { fields: { prompt: "Keep working" } }));
  try {
    const running = await eventually("streaming device UI", async () => {
      const update = await phone.update(page.version);
      return update.kind === "snapshot" && JSON.stringify(update.snapshot.root).includes("Live draft") && update.snapshot;
    });
    const steer = composer(running).submit_bindings.find(b => b.target.payload.followup_mode === "steer");
    assert.equal(steer.target.payload.session_id, second);
    const queued = await phone.act(steer.target, { fields: { prompt: "Add basil" } });
    assert.equal(queued.session_id, second);
    assert.ok(queued.items.some(item => item.mode === "steer" && item.content === "Add basil"));
    await phone.act(control(running, "stop_turn"));
  } finally {
    model.finish();
    await turn;
  }
  assert.ok((await events(second)).some(event => event.kind === "cancelled"));
}

export async function exerciseDeviceUi(call, token, other, model) {
  await rejectDeviceUi(call, null);
  for (const endpoint of ["", "/session", "/live"]) {
    await call("/internal/device-ui" + endpoint, token, { device_id: other.device_id }, 404);
  }
  await seed(call, token, model);
  const secrets = [token, other.device_token, model.key, "ghp_cloud_token", "token_hash"];
  const phone = client(call, token, secrets);
  const peer = client(call, other.device_token, secrets);
  const events = async id => (await call("/sessions/" + id + "/events", token)).events;
  const page = await exerciseSelection(phone, peer, other.device_id);
  await exerciseApproval(phone, call, token);
  await exerciseSend(phone, page, model, events);
  await exerciseRunning(phone, model, events);
  await phone.act(control(await phone.snapshot(), "new_thread"));
  await phone.act(composer(await phone.snapshot()), { fields: { prompt: "New garden thread" } });
  const createdPage = await phone.snapshot();
  const created = control(createdPage, "select_session", node => node.active);
  const id = created.payload.session_id;
  assert.ok(id.startsWith("thread-"));
  assert.ok((await events(id)).some(event => event.payload.content === "New garden thread"));
  await phone.act(control(createdPage, "archive_session", node => node.payload.session_id === id));
  const { threads } = await call("/sync/changes?after_rev=0", other.device_token);
  assert.ok(threads.some(t => t.session_id === id && t.archived));
  assert.ok(thread(await peer.snapshot(), first).active);
  console.log("Per-device plugin UI, approvals, image turn, live controls and archive passed");
}
