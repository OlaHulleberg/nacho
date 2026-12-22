import { test } from "node:test";
import assert from "node:assert/strict";
import { boot } from "../app.js";
import { capturePositions, previewNode } from "../render/motion.js";
import { installFakeDom } from "./fake-dom.js";
import { fakeTransport, tick } from "./harness.js";

const spec = {
  service: "svc", action_id: "save", field_id: "name", text_id: "draft", skip_prefix: "/",
  replacement: { type: "scroll", id: "items", mode: "virtualized_tail", children: [
    { type: "box", style: { key: "first" }, children: [{ type: "selectable_text", id: "draft", value: "" }] },
  ] },
};
const action = { service: "svc", action_id: "save", surface_id: "name", payload: { text: "Alpha" } };

test("the local preview accepts Enter and button payloads without changing the template", () => {
  const click = { ...action, surface_id: "save-button", payload: { fields: { name: "  Alpha " } } };
  const result = previewNode(spec, click);
  assert.deepEqual(result, previewNode(spec, action));
  assert.equal(result.children[0].children[0].value, "Alpha");
  assert.equal(spec.replacement.children[0].children[0].value, "");
  assert.equal(previewNode(spec, { ...action, payload: { text: "/skip" } }), null);
  assert.equal(previewNode(spec, { ...action, service: "other" }), null);
});

test("a submitted layout moves once and retains the focused input across acknowledgement", async () => {
  const { win, doc } = installFakeDom();
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const field = {
    type: "box", style: { key: "input", layout_transition: { on_action: "save", duration_ms: 330 } },
    children: [{ type: "composer", field_id: "name", service: "svc", action_id: "save" }],
  };
  const intro = { type: "box", style: { submit_preview: spec }, children: [{ type: "text", value: "Welcome" }] };
  const snapshot = { root: { type: "column", children: [intro, field] } };
  const transport = fakeTransport(snapshot);
  const { promise, resolve } = Promise.withResolvers();
  transport.dispatchAction = () => promise;
  const app = boot(transport, { root, window: win });
  await tick();
  win.flushFrames();
  const input = root.querySelector(".n-composer-input");
  input.focus();
  const box = root.querySelector("[data-layout-duration]");
  const animations = [];
  box.getBoundingClientRect = () => ({ left: 10, top: root.textContent.includes("Welcome") ? 100 : 300 });
  box.animate = (...args) => animations.push(args);
  const saved = app.dispatch(action);
  win.flushFrames();
  assert.ok(root.textContent.includes("Alpha"));
  assert.equal(animations[0][0][0].translate, "0px -200px");
  snapshot.root.children[0] = previewNode(spec, action);
  snapshot.root.children[0].children[0].children[0].id = "recorded";
  resolve({ ok: true });
  await saved;
  win.flushFrames();
  assert.equal(animations.length, 1);
  assert.equal(root.querySelector(".n-composer-input"), input);
  assert.equal(doc.activeElement, input);
  win.matchMedia = () => ({ matches: true });
  assert.equal(capturePositions(root, "save", win), null);
  app.destroy();
});

function motionBox(effect, token = "first", value = "Label") {
  const pulse = effect === "tint_pulse";
  const text_motion = effect && {
    effect, token, tint: "accent", duration_ms: pulse ? 1800 : 320, delay_ms: pulse ? 120 : 0,
  };
  return {
    type: "box", style: { key: "label", text_motion },
    children: [{ type: "rich_text", tone: "default", value, truncate: true }],
  };
}

async function motionHarness(initial, reduced = false) {
  const { win, doc } = installFakeDom();
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const animations = [];
  const preference = {
    matches: reduced,
    addEventListener(_, callback) { this.change = callback; },
    removeEventListener() {},
  };
  win.matchMedia = () => preference;
  const create = doc.createElement.bind(doc);
  doc.createElement = (tag) => {
    const el = create(tag);
    el.animate = (frames, options) => {
      const animation = { el, frames, options, cancel() { this.cancelled = true; } };
      animations.push(animation);
      return animation;
    };
    return el;
  };
  const snapshot = { root: initial };
  const app = boot(fakeTransport(snapshot), { root, window: win });
  await tick();
  win.flushFrames();
  return {
    animations, app, preference, root,
    async show(node) {
      snapshot.root = node;
      await app.refresh();
      win.flushFrames();
    },
    reduce(value) {
      preference.matches = value;
      preference.change();
      win.flushFrames();
    },
  };
}

test("text motion targets only glyphs and plays each operation once", async () => {
  const { show, animations, app, root } = await motionHarness(motionBox());
  await show(motionBox("tint_pulse"));
  await show(motionBox("tint_pulse"));
  assert.equal(animations.length, 1);
  const [pulse] = animations;
  assert.equal(pulse.el, root.querySelector("[data-text-key]").firstChild);
  assert.equal(pulse.options.delay, 120);
  assert.equal(pulse.options.duration, 1800);
  assert.ok(pulse.options.iterations * 1800 + 120 <= 60000);
  assert.deepEqual(pulse.frames.map((f) => f.offset), [0, 0.4, 0.8, 1]);
  assert.equal(pulse.frames[1]["--n-text-tint"], "40%");
  assert.match(pulse.el.style.getPropertyValue("color"), /in srgb.*--nacho-accent.*--n-text-tint/);
  const selected = motionBox("tint_pulse");
  selected.style.text_motion.tint = "default";
  selected.children[0].tone = "accent";
  await show(selected);
  assert.equal(animations.length, 1);
  assert.match(pulse.el.style.getPropertyValue("color"), /in srgb.*--nacho-accent.*--nacho-text/);
  await show(motionBox("tint_rise", "first", "Replacement"));
  assert.equal(root.textContent, "Replacement");
  assert.ok(pulse.cancelled);
  const rise = animations[1];
  assert.equal(rise.options.duration, 320);
  assert.equal(rise.frames[0]["--n-text-tint"], "68%");
  assert.equal(rise.frames[0].translate, "0 2px");
  assert.equal(rise.frames[1].offset, 200 / 320);
  await show(motionBox("tint_rise", "first", "Another label"));
  await show({ type: "text", value: "Removed" });
  assert.ok(rise.cancelled);
  await show(motionBox("tint_rise"));
  await show(motionBox());
  await show(motionBox("tint_rise"));
  assert.equal(animations.length, 2);
  await show(motionBox("tint_rise", "fast"));
  assert.equal(animations.length, 3);
  app.destroy();
  assert.ok(animations[2].cancelled);
});

test("initial, unsupported and reduced text transitions stay static", async () => {
  const { show, animations, app, root, reduce } = await motionHarness(motionBox("tint_rise"));
  const group = motionBox("tint_pulse");
  group.children.push({ type: "text", value: "Extra" });
  await show(group);
  assert.equal(animations.length, 0);
  await show(motionBox("tint_pulse", "second"));
  assert.equal(animations.length, 1);
  reduce(true);
  assert.ok(animations[0].cancelled);
  assert.match(root.querySelector("[data-text-key]").firstChild.style.getPropertyValue("color"), /18%/);
  await show(motionBox("tint_rise", "second"));
  reduce(false);
  await show(motionBox("tint_rise", "second"));
  assert.equal(animations.length, 1);
  app.destroy();
});

test("dismiss button disables immediately without spinner and declarative exit reverses on failure", async () => {
  const { win, doc } = installFakeDom();
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const animations = [];
  const create = doc.createElement.bind(doc);
  doc.createElement = (tag) => {
    const el = create(tag);
    el.getBoundingClientRect = () => ({ left: 0, top: 0, width: 200, height: 48 });
    el.animate = (frames, options) => {
      const animation = { el, frames, options, cancelled: false, cancel() { this.cancelled = true; } };
      animations.push(animation);
      return animation;
    };
    return el;
  };
  const snapshot = {
    root: {
      type: "column",
      children: [
        {
          type: "box",
          style: {
            key: "banner-1",
            exit: {
              kind: "slide_up",
              duration_ms: 180,
              collapse: true,
              on: [{ service: "svc.banner", action_id: "dismiss_banner" }],
            },
          },
          children: [
            {
              type: "action_button",
              id: "dismiss-btn",
              label: "",
              icon: "x",
              service: "svc.banner",
              action_id: "dismiss_banner",
            },
          ],
        },
        {
          type: "action_button",
          id: "explicit-loading",
          label: "Working",
          loading: true,
          service: "svc.banner",
          action_id: "other",
        },
      ],
    },
  };
  const transport = fakeTransport(snapshot);
  const { promise, resolve } = Promise.withResolvers();
  transport.dispatchAction = () => promise;
  const app = boot(transport, { root, window: win });
  await tick();
  win.flushFrames();

  const explicitBtn = root.querySelector('[data-surface-id="explicit-loading"]');
  assert.ok(explicitBtn.classList.contains("is-spinning"));

  const dismissBtn = root.querySelector('[data-surface-id="dismiss-btn"]');
  const pending = app.dispatch({
    surface_id: "dismiss-btn",
    plugin_id: "",
    service: "svc.banner",
    action_id: "dismiss_banner",
    payload: null,
  });
  win.flushFrames();

  assert.ok(dismissBtn.classList.contains("is-pending"));
  assert.ok(!dismissBtn.classList.contains("is-spinning"));
  assert.equal(animations.length, 1);
  assert.equal(animations[0].frames[0].height, "48px");
  assert.equal(animations[0].frames[1].height, "0px");
  assert.equal(animations[0].options.duration, 180);

  resolve({ ok: false, message: "failed" });
  await pending;
  win.flushFrames();
  assert.equal(animations[0].cancelled, true);
  assert.ok(!dismissBtn.classList.contains("is-pending"));
  app.destroy();
});

test("collapsible renders single rotating chevron and animated grid body wrapper", async () => {
  const { win, doc } = installFakeDom();
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const snapshot = {
    root: {
      type: "collapsible",
      id: "acc-1",
      title: "Details",
      default_open: false,
      children: [{ type: "text", value: "Inside" }],
    },
  };
  const app = boot(fakeTransport(snapshot), { root, window: win });
  await tick();
  win.flushFrames();
  const coll = root.querySelector(".n-coll");
  assert.ok(coll);
  assert.ok(!coll.classList.contains("is-open"));
  const chevron = coll.querySelector(".n-coll-chevron");
  assert.ok(chevron);
  assert.equal(coll.querySelector(".n-coll-left").children[1], chevron);
  assert.equal(coll.querySelector(".n-coll-body-wrap"), null);
  coll.querySelector(".n-coll-head").click();
  win.flushFrames();
  assert.ok(coll.classList.contains("is-open"));
  assert.equal(coll.querySelector(".n-coll-chevron"), chevron);
  assert.equal(coll.querySelector(".n-coll-head").getAttribute("aria-expanded"), "true");
  assert.ok(coll.querySelector(".n-coll-body-wrap"));
  app.destroy();
});

test("collapsible exposes the icon meaning and status without duplicating visible text", async () => {
  const { win, doc } = installFakeDom();
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const snapshot = {
    root: {
      type: "collapsible",
      id: "move",
      icon: '<svg aria-label="Move" viewBox="0 0 16 16"><path d="M4 5 8 1 12 5"/></svg>',
      title: "Page 3",
      subtitle: "Up",
      trailing: "ok",
    },
  };
  const app = boot(fakeTransport(snapshot), { root, window: win });
  await tick();
  win.flushFrames();
  const button = root.querySelector(".n-coll-head");
  assert.equal(button.querySelector(".n-coll-left").children[0], button.querySelector(".n-coll-chevron"));
  assert.equal(button.getAttribute("aria-label"), "Move, Page 3, Up, ok");
  assert.equal(button.getAttribute("title"), "Move");
  assert.equal(button.getAttribute("aria-expanded"), "false");
  assert.equal(button.querySelector(".n-coll-title").textContent, "Page 3");
  assert.equal(button.querySelector(".n-coll-icon").getAttribute("viewBox"), "0 0 16 16");
  assert.ok(!button.textContent.includes("Move"));
  app.destroy();
});

test("mounted button outside exiting banner does not trigger unrelated sibling exit", async () => {
  const { win, doc } = installFakeDom();
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const animations = [];
  const create = doc.createElement.bind(doc);
  doc.createElement = (tag) => {
    const el = create(tag);
    el.getBoundingClientRect = () => ({ left: 0, top: 0, width: 200, height: 48 });
    el.animate = (frames, options) => {
      const animation = { el, frames, options, cancelled: false, cancel() { this.cancelled = true; } };
      animations.push(animation);
      return animation;
    };
    return el;
  };
  const snapshot = {
    root: {
      type: "column",
      children: [
        {
          type: "box",
          style: {
            key: "banner-1",
            exit: {
              kind: "slide_up",
              duration_ms: 180,
              collapse: true,
              on: [{ service: "svc.banner", action_id: "dismiss_banner" }],
            },
          },
          children: [
            {
              type: "action_button",
              id: "dismiss-inside",
              label: "",
              icon: "x",
              service: "svc.banner",
              action_id: "dismiss_banner",
            },
          ],
        },
        {
          type: "action_button",
          id: "outside-btn",
          label: "Outside",
          service: "svc.banner",
          action_id: "dismiss_banner",
        },
      ],
    },
  };
  const transport = fakeTransport(snapshot);
  const { promise, resolve } = Promise.withResolvers();
  transport.dispatchAction = () => promise;
  const app = boot(transport, { root, window: win });
  await tick();
  win.flushFrames();

  const pending = app.dispatch({
    surface_id: "outside-btn",
    plugin_id: "",
    service: "svc.banner",
    action_id: "dismiss_banner",
    payload: null,
  });
  win.flushFrames();
  assert.equal(animations.length, 0);

  resolve({ ok: true });
  await pending;
  app.destroy();
});
