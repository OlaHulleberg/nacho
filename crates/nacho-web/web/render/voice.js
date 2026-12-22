import { fieldState } from "../state.js";
import { h } from "./h.js";
import { icon } from "../icons.js";

/**
 * @typedef {import("./index.js").RenderCtx} RenderCtx
 * @typedef {import("../types.js").ComposerNode} ComposerNode
 * @typedef {import("../state.js").ClientState} ClientState
 * @typedef {Omit<import("../types.js").UiActionReq, "surface_id">} Target
 * @typedef {import("../types.js").AudioAttachment} Clip
 * @typedef {{id: string, phase: string, percent?: number, message?: string, text?: string}} Progress
 * @typedef {{key: string, phase: "starting"|"recording"|"saving"|"dictating"|"working"|"failed", stop: (save: boolean) => void, meter?: HTMLElement, seconds: number, status?: string, percent?: number, retry?: () => void}} VoiceSession
 */

const rate = 16000;
const limit = 60;

/** @param {Float32Array} samples */
export function encodeWav(samples) {
  const view = new DataView(new ArrayBuffer(44 + samples.length * 2));
  view.setUint32(0, 0x52494646);
  view.setUint32(4, view.byteLength - 8, true);
  view.setUint32(8, 0x57415645);
  view.setUint32(12, 0x666d7420);
  view.setUint32(16, 16, true);
  view.setUint16(20, 1, true);
  view.setUint16(22, 1, true);
  view.setUint32(24, rate, true);
  view.setUint32(28, rate * 2, true);
  view.setUint16(32, 2, true);
  view.setUint16(34, 16, true);
  view.setUint32(36, 0x64617461);
  view.setUint32(40, samples.length * 2, true);
  samples.forEach((value, i) => view.setInt16(44 + i * 2, Math.max(-32768, Math.min(32767, Math.round(value * 32768))), true));
  return new Uint8Array(view.buffer);
}

/** @param {number} seconds */
function duration(seconds) {
  return Math.floor(seconds / 60) + ":" + String(Math.floor(seconds % 60)).padStart(2, "0");
}

/** @param {Blob[]} chunks @param {AudioContext} context @param {ClientState} state */
async function attachment(chunks, context, state) {
  const decoder = context.sampleRate === rate ? context : new OfflineAudioContext(1, 1, rate);
  const buffer = await decoder.decodeAudioData(await new Blob(chunks).arrayBuffer());
  const frames = Math.min(buffer.length, limit * rate);
  if (!frames) throw new Error("No sound recorded");
  const samples = new Float32Array(frames);
  for (let channel = 0; channel < buffer.numberOfChannels; channel++) {
    const data = buffer.getChannelData(channel);
    for (let i = 0; i < frames; i++) samples[i] += data[i] / buffer.numberOfChannels;
  }
  const bytes = encodeWav(samples);
  let binary = "";
  for (let i = 0; i < bytes.length; i += 8192) binary += String.fromCharCode(...bytes.subarray(i, i + 8192));
  return {
    id: "voice_" + state.nextAttachmentId++, name: "Voice message · " + duration(frames / rate),
    mime_type: "audio/wav", size_bytes: bytes.length, duration_ms: Math.round(1000 * frames / rate), data_base64: btoa(binary),
  };
}

/** @param {VoiceSession} session @param {AnalyserNode} analyser */
function listen(session, analyser) {
  const data = new Float32Array(analyser.fftSize);
  const levels = new Float32Array(41);
  const start = performance.now();
  return setInterval(() => {
    session.seconds = (performance.now() - start) / 1000;
    if (session.seconds >= limit) return session.stop(true);
    analyser.getFloatTimeDomainData(data);
    const rms = Math.sqrt(data.reduce((sum, n) => sum + n * n, 0) / data.length);
    levels.copyWithin(0, 1);
    levels[levels.length - 1] = Math.min(1, rms * 5) ** 0.75;
    const bars = session.meter?.querySelectorAll("i");
    bars?.forEach((el, i) => {
      const taper = Math.sqrt(1 - Math.abs(i / 20 - 1));
      el.style.height = (2 + 19 * levels[i] * (0.33 + taper * 0.67)) + "px";
      el.style.opacity = String(0.28 + 0.72 * levels[i]);
    });
    const timer = session.meter?.querySelector("time");
    if (timer) timer.textContent = duration(session.seconds);
  }, 50);
}

/** @param {ClientState} state @param {string} key @param {string} text */
function insertTranscript(state, key, text) {
  const entry = fieldState(state, key);
  const [start, end] = entry.selection ?? [entry.value.length, entry.value.length];
  const before = entry.value.slice(0, start);
  const after = entry.value.slice(end);
  const prefix = before + (/\S$/.test(before) ? " " : "") + text.trim();
  entry.value = prefix + (/^[\p{L}\p{N}]/u.test(after) ? " " : "") + after;
  entry.selection = [prefix.length, prefix.length, "none"];
  entry.dirty = true;
  entry.revision = (entry.revision ?? 0) + 1;
}

/** @param {RenderCtx} ctx @param {string} key @param {Target} target @param {Clip} clip */
async function transcribe(ctx, key, target, clip) {
  const state = ctx.state;
  let id = "";
  let cancelled = false;
  const invoke = (/** @type {object} */ payload) =>
    ctx.invoke({ surface_id: "voice-input", ...target, payload });
  function cancel() {
    if (!id || cancelled) return;
    cancelled = true;
    void invoke({ op: "cancel", id }).catch(() => {});
  }
  /** @type {VoiceSession} */
  const session = {
    key, phase: "working", seconds: 0, status: "Preparing…",
    stop: () => {
      if (state.voice !== session) return;
      state.voice = null;
      cancel();
      ctx.requestRender();
    },
  };
  state.voice = session;
  ctx.requestRender();
  try {
    while (state.voice === session) {
      const result = await invoke(id ? { op: "poll", id } : { op: "start", clip });
      const progress = /** @type {{progress?: Progress} | null} */ (result.data)?.progress;
      if (!result.ok || !progress?.id) throw new Error(result.message || "Transcription unavailable.");
      id = progress.id;
      if (state.voice !== session) return cancel();
      if (progress.phase === "complete" && progress.text?.trim()) {
        insertTranscript(state, key, progress.text);
        state.voice = null;
        return;
      }
      if (progress.phase === "failed" || progress.phase === "complete") {
        id = "";
        throw new Error(progress.message || "No speech detected.");
      }
      session.percent = progress.percent;
      session.status = progress.phase === "downloading" ? "Downloading model · " + progress.percent + "%"
        : progress.phase === "verifying" ? "Verifying model…"
        : progress.phase === "transcribing" ? "Transcribing…" : "Preparing…";
      ctx.requestRender();
      await new Promise((resolve) => setTimeout(resolve, 300));
    }
  } catch (error) {
    if (state.voice !== session) return;
    cancel();
    session.phase = "failed";
    session.status = error instanceof Error ? error.message : "Transcription failed.";
    session.retry = () => {
      if (state.voice === session) void transcribe(ctx, key, target, clip);
    };
  } finally {
    ctx.requestRender();
  }
}

/** @param {RenderCtx} ctx @param {string} key @param {Target} [target] */
async function record(ctx, key, target) {
  const state = ctx.state;
  /** @type {VoiceSession} */
  const session = { key, phase: "starting", seconds: 0, stop: () => finish() };
  state.voice = session;
  ctx.requestRender();
  /** @type {MediaStream | undefined} */
  let stream;
  /** @type {AudioContext | undefined} */
  let context;
  /** @type {number | undefined} */
  let timer;
  function release() {
    clearInterval(timer);
    stream?.getTracks().forEach((track) => track.stop());
  }
  function finish(error = false) {
    release();
    if (state.voice !== session) return;
    void context?.close();
    state.voice = null;
    if (error) {
      ctx.toast("Couldn't record. Check microphone access and try again.", "danger");
    }
    ctx.requestRender();
  }
  try {
    const options = /** @type {const} */ ({ latencyHint: "interactive", sinkId: { type: "none" } });
    context = new AudioContext(options);
    if (context.state === "suspended") void context.resume().catch(() => {});
    const audio = context;
    stream = await navigator.mediaDevices.getUserMedia({ audio: { channelCount: 1 } });
    if (state.voice !== session) return release();
    const recorder = new MediaRecorder(stream);
    const analyser = audio.createAnalyser();
    audio.createMediaStreamSource(stream).connect(analyser);
    /** @type {Blob[]} */
    const chunks = [];
    recorder.ondataavailable = (event) => chunks.push(event.data);
    recorder.onerror = () => finish(true);
    recorder.onstop = async () => {
      release();
      if (state.voice !== session) return;
      if (session.phase !== "saving") return finish(true);
      try {
        const clip = await attachment(chunks, audio, state);
        if (state.voice !== session) return;
        finish();
        if (target) void transcribe(ctx, key, target, clip);
        else state.audio.set(key, [...(state.audio.get(key) ?? []), clip]);
      } catch {
        finish(true);
      }
    };
    session.stop = (save) => {
      if (!save) return finish();
      if (session.phase !== "recording") return;
      session.phase = "saving";
      if (recorder.state === "recording") recorder.stop();
      release();
      ctx.requestRender();
    };
    recorder.start();
    session.phase = "recording";
    timer = listen(session, analyser);
    ctx.requestRender();
  } catch {
    finish(true);
  }
}

/** @param {RenderCtx} ctx @param {string} key @param {import("../types.js").InteractiveDictation} app */
async function dictate(ctx, key, app) {
  /** @type {VoiceSession} */
  const session = {
    key, phase: "dictating", seconds: 0,
    stop: () => {
      if (ctx.state.voice !== session) return;
      ctx.state.voice = null;
      void ctx.dispatch({ surface_id: "voice-stop", ...app.stop });
      ctx.requestRender();
    },
  };
  ctx.state.voice = session;
  ctx.requestRender();
  const ok = await ctx.dispatch({ surface_id: "voice-start", ...app.start });
  if (ok === false && ctx.state.voice === session) {
    ctx.state.voice = null;
    ctx.requestRender();
  }
}

/** @param {string} label @param {string} glyph @param {(e: MouseEvent) => void} click */
function button(label, glyph, click) {
  return h("button", {
    type: "button", class: "n-btn n-btn-icon is-icon-only n-voice-button" + (glyph === "loader-circle" ? " is-spinning" : ""), title: label, "aria-label": label,
    on: { mousedown: (e) => e.preventDefault(), click },
  }, h("span", { class: "n-btn-glyph" }, icon(glyph, 16)));
}

/** @param {ComposerNode} node @param {RenderCtx} ctx @param {string} key */
export function voiceControl(node, ctx, key) {
  const state = ctx.state;
  const session = state.voice;
  if (session?.key === key) {
    const busy = ["starting", "saving", "working"].includes(session.phase);
    const label = session.retry ? "Retry transcription" : busy ? "Cancel" : session.phase === "dictating" ? "Finish dictation" : "Stop recording · Esc to discard";
    return button(label, session.retry ? "mic" : busy ? "loader-circle" : "square", (e) => {
      focusComposer(e);
      if (session.retry) session.retry();
      else session.stop(!busy);
    });
  }
  const local = ["localhost", "127.0.0.1", "[::1]"].includes(globalThis.location?.hostname);
  const dictation = local ? node.dictation : undefined;
  const app = dictation && "start" in dictation ? dictation : undefined;
  const target = dictation && "transcribe" in dictation ? dictation.transcribe : undefined;
  const capture = typeof MediaRecorder !== "undefined" && typeof AudioContext !== "undefined"
    && typeof OfflineAudioContext !== "undefined"
    && typeof globalThis.navigator?.mediaDevices?.getUserMedia === "function";
  if (!app && (!capture || (!target && !node.supports_audio))) return null;
  const label = app ? "Dictate with " + app.label : target ? "Dictate locally" : "Record audio";
  return button(label, "mic", (event) => {
    if (state.voice) return;
    focusComposer(event);
    if (app) void dictate(ctx, key, app);
    else if (target || (state.audio.get(key)?.length ?? 0) < 4) void record(ctx, key, target);
    else ctx.toast("Up to four recordings per message.");
  });
}

/** @param {MouseEvent} event */
function focusComposer(event) {
  const el = /** @type {HTMLElement} */ (event.currentTarget);
  el.closest(".n-composer")?.querySelector("textarea")?.focus({ preventScroll: true });
}

/** @param {RenderCtx} ctx @param {string} key */
export function voiceTray(ctx, key) {
  const session = ctx.state.voice;
  const clips = ctx.state.audio.get(key) ?? [];
  const active = session?.key === key && session.phase !== "dictating";
  if (!clips.length && !active) return null;
  return h("div", { key: "voice", class: "n-voice-tray" }, [
    clips.map((clip) => h("div", { key: clip.id, class: "n-voice-pill" }, [
      icon("mic", 14), clip.name, button("Remove recording", "x", () => {
        ctx.state.audio.set(key, clips.filter((item) => item !== clip));
        ctx.requestRender();
      }),
    ])),
    active && (session.phase === "working" || session.phase === "failed") ? h("div", {
      key: "notice", class: "n-voice-pill is-live n-voice-notice" + (session.retry ? " is-error" : ""), role: "status",
    }, [
      h("span", { class: "n-voice-status", title: session.status }, session.status),
      session.percent != null && !session.retry && h("progress", { max: 100, value: session.percent, "aria-label": "Speech model download" }),
      session.retry && h("button", {
        type: "button", class: "n-voice-retry", on: { mousedown: (e) => e.preventDefault(), click: session.retry },
      }, "Retry"),
      button("Discard recording", "x", () => session.stop(false)),
    ]) : active && h("div", {
      class: "n-voice-pill is-live", role: "status", "aria-label": "Voice recording",
      hooks: { create: (el) => { session.meter = el; }, update: (el) => { session.meter = el; } },
    }, [
      h("span", { class: "n-voice-dot" }),
      session.phase === "recording" ? [
        h("span", { class: "n-wave", "aria-hidden": "true" }, Array.from({ length: 41 }, () => h("i", null))),
        h("time", null, duration(session.seconds)),
      ] : session.phase === "starting" ? "Starting…" : "Saving…",
      button("Discard recording", "x", () => session.stop(false)),
    ]),
  ]);
}
