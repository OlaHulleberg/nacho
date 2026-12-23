import { test } from "node:test";
import assert from "node:assert/strict";
import { FakeEvent, installFakeDom } from "./fake-dom.js";
import { boot } from "../app.js";
import { fakeTransport, tick } from "./harness.js";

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

test("a remote page never hands local dictation to the server", async (t) => {
  mockMic(t);
  globalThis.location = { hostname: "remote.example" };
  const { app, root } = await composer(local);
  t.after(() => app.destroy());
  assert.equal(root.querySelector(".n-voice-button"), null);
});
