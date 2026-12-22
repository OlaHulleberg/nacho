import { test } from "node:test";
import assert from "node:assert/strict";
import { FakeEvent, installFakeDom } from "./fake-dom.js";
import { boot } from "../app.js";
import { fakeTransport, tick } from "./harness.js";
import { encodeWav } from "../render/voice.js";

test("voice encoder writes little endian 16kHz mono with signed, saturated samples", () => {
  const bytes = encodeWav(Float32Array.of(-2, 0, 0.5, 2));
  const view = new DataView(bytes.buffer);
  assert.equal(new TextDecoder().decode(bytes.slice(0, 4)), "RIFF");
  assert.equal(view.getUint32(4, true), 44);
  assert.equal(view.getUint32(24, true), 16000);
  assert.equal(view.getUint32(40, true), 8);
  assert.deepEqual([...bytes.slice(44)], [0, 128, 0, 0, 0, 64, 255, 127]);
});

async function composer(node) {
  const { win, doc } = installFakeDom({ width: 1280 });
  const transport = fakeTransport({
    root: {
      type: "composer", field_id: "draft", service: "chat", action_id: "send", ...node,
      bottom_right: [{ type: "action_button", id: "send", variant: "circle_send", field_ids: ["draft"], action_id: "send" }],
    },
  });
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const app = boot(transport, { root, window: win });
  const flush = async () => { await tick(); win.flushFrames(); };
  await flush();
  return { root, app, transport, flush };
}

test("unavailable voice input is absent and localhost dictation targets the focused field", async () => {
  const unavailable = await composer({});
  assert.equal(unavailable.root.querySelector(".n-voice-button"), null);
  unavailable.app.destroy();
  globalThis.location = { hostname: "localhost" };
  const action = (action_id) => ({ plugin_id: "test", service: "voice", action_id, payload: null });
  const { root, app, transport, flush } = await composer({
    dictation: { label: "Local", start: action("start"), stop: action("stop") },
  });
  try {
    root.querySelector(".n-voice-button").click();
    await flush();
    assert.equal(root.ownerDocument.activeElement, root.querySelector("textarea"));
    root.querySelector(".n-voice-button").click();
    await flush();
    assert.deepEqual(transport.actions.map((a) => a.action_id), ["start", "stop"]);
  } finally {
    app.destroy();
    delete globalThis.location;
  }
});

function mockMic(t) {
  let stopped = 0;
  Object.defineProperty(globalThis.navigator, "mediaDevices", {
    configurable: true, value: { getUserMedia: async () => {
      let live = true;
      return { getTracks: () => [{ stop() { if (live) stopped++; live = false; } }] };
    } },
  });
  globalThis.AudioContext = class {
    createAnalyser() { return { fftSize: 64, getFloatTimeDomainData() {} }; }
    createMediaStreamSource() { return { connect() {} }; }
    async close() {}
  };
  globalThis.OfflineAudioContext = class {
    constructor(channels, frames, rate) { assert.equal(rate, 16000); }
    async decodeAudioData() { return { length: 16, numberOfChannels: 1, getChannelData: () => new Float32Array(16) }; }
  };
  globalThis.MediaRecorder = class {
    start() { this.state = "recording"; }
    stop() { this.state = "inactive"; this.ondataavailable({ data: new Blob(["clip"]) }); this.onstop(); }
  };
  t.after(() => {
    delete globalThis.OfflineAudioContext;
    delete globalThis.AudioContext;
    delete globalThis.MediaRecorder;
    delete globalThis.navigator.mediaDevices;
    delete globalThis.location;
  });
  return () => stopped;
}

test("capture can be discarded or stopped, then sent without text by button or Enter", async (t) => {
  const stopped = mockMic(t);
  const { root, app, transport, flush } = await composer({ supports_audio: true });
  const mic = () => root.querySelector(".n-composer-right .n-voice-button");
  const press = async () => { mic().click(); await flush(); };
  const key = (key) => root.querySelector("textarea").dispatchEvent(new FakeEvent("keydown", { key, bubbles: true }));
  try {
    const buttons = root.querySelectorAll(".n-composer-right button");
    assert.equal(buttons.at(-2), mic());
    await press();
    assert.ok(root.querySelector(".n-wave"));
    key("Escape");
    await flush();
    assert.equal(stopped(), 1);
    assert.equal(app.state.audio.size, 0);
    for (const submit of [() => root.querySelector(".n-btn-circle-send").click(), () => key("Enter")]) {
      await press();
      await press();
      await flush();
      assert.equal(app.state.audio.get("draft").length, 1);
      submit();
      await flush();
      const clip = transport.actions.at(-1).payload.audio[0];
      assert.equal(clip.mime_type, "audio/wav");
      assert.equal(atob(clip.data_base64).slice(0, 4), "RIFF");
      assert.equal(app.state.audio.size, 0);
    }
    assert.equal(transport.actions.length, 2);
    assert.equal(stopped(), 3);
    await press();
    await press();
    await flush();
    const [saved] = app.state.audio.get("draft");
    transport.dispatchAction = async () => ({ ok: false, message: "Unsupported input" });
    key("Enter");
    await flush();
    assert.deepEqual(app.state.audio.get("draft"), [saved]);
    root.querySelector(".n-voice-pill button").click();
    await flush();
    assert.equal(app.state.audio.get("draft").length, 0);
  } finally {
    app.destroy();
  }
});

const local = { dictation: { transcribe: { plugin_id: "local", service: "voice", action_id: "transcribe" } } };

test("local dictation shows progress, retries the original audio, and edits the draft without sending", async (t) => {
  const stopped = mockMic(t);
  globalThis.location = { hostname: "localhost" };
  const { app, root, transport, flush } = await composer(local);
  t.after(() => app.destroy());
  const actions = [];
  const phases = [
    { phase: "downloading", percent: 46 }, { phase: "failed", message: "Download interrupted" },
    { phase: "transcribing" }, { phase: "complete", text: "my new" },
  ];
  transport.dispatchAction = async (req) => {
    actions.push(req);
    return { ok: true, data: { progress: { id: "job", ...phases.shift() } } };
  };
  const press = async () => { root.querySelector(".n-composer-right .n-voice-button").click(); await flush(); };
  await press();
  await press();
  await flush();
  assert.ok(root.querySelector("progress"));
  const editor = root.querySelector("textarea");
  editor.value = "Keep draft";
  editor.setSelectionRange(5, 5);
  editor.dispatchEvent(new FakeEvent("input", { bubbles: true }));
  await new Promise((resolve) => setTimeout(resolve, 350));
  await flush();
  root.querySelector(".n-voice-retry").click();
  await flush();
  assert.equal(app.state.voice.status, "Transcribing…");
  await new Promise((resolve) => setTimeout(resolve, 350));
  await flush();
  assert.equal(editor.value, "Keep my new draft");
  assert.equal(editor.selectionStart, 11);
  assert.equal(stopped(), 1);
  assert.equal(app.state.voice, null);
  assert.equal(app.state.audio.size, 0);
  assert.equal(actions[0].payload.clip, actions[2].payload.clip);
  assert.ok(actions.every((req) => req.action_id === "transcribe"));
});

test("cancel while a voice job is starting cancels the late result without inserting text", async (t) => {
  mockMic(t);
  globalThis.location = { hostname: "127.0.0.1" };
  const { app, root, transport, flush } = await composer(local);
  t.after(() => app.destroy());
  let resolve;
  const calls = [];
  transport.dispatchAction = async (req) => {
    calls.push(req.payload.op);
    if (req.payload.op === "start") return new Promise((finish) => { resolve = finish; });
    return { ok: true };
  };
  const press = async () => { root.querySelector(".n-composer-right .n-voice-button").click(); await flush(); };
  await press();
  await press();
  await flush();
  root.querySelector(".n-voice-notice button").click();
  resolve({ ok: true, data: { progress: { id: "job", phase: "complete", text: "discard" } } });
  await flush();
  assert.deepEqual(calls, ["start", "cancel"]);
  assert.equal(root.querySelector("textarea").value, "");
  assert.equal(app.state.voice, null);
});

test("a remote page never hands local dictation to the server", async (t) => {
  mockMic(t);
  globalThis.location = { hostname: "remote.example" };
  const { app, root } = await composer(local);
  t.after(() => app.destroy());
  assert.equal(root.querySelector(".n-voice-button"), null);
});
