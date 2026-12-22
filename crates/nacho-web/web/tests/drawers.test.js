import { test } from "node:test";
import assert from "node:assert/strict";

import { FakeEvent, installFakeDom } from "./fake-dom.js";
import { boot } from "../app.js";

/** @param {any} snapshot */
function fakeTransport(snapshot) {
  /** @type {any[]} */
  const actions = [];
  return {
    actions,
    async fetchSnapshot() { return snapshot; },
    async dispatchAction(/** @type {any} */ req) { actions.push(req); return { ok: true }; },
    subscribe() { return () => {}; },
    assetUrl(/** @type {string} */ path) { return `/web/${path}`; },
    authState() { return /** @type {const} */ ("ready"); },
    renderAuthView() {},
    async signOut() {},
  };
}

const tick = () => new Promise((resolve) => setTimeout(resolve, 0));

/** @param {any} style @param {any[]} [children] */
const box = (style, children = []) => ({ type: "box", style, children });

/** @param {string} id */
const item = (id) => ({ type: "list_item", id, title: id, service: "test.ui", action_id: "open", payload: { id } });

function pageView({ topbar = true, nav = box({ axis: "vertical", width: 212, full_height: true }, [item("nav-a"), item("nav-b")]) } = {}) {
  const header = box({ axis: "horizontal", height: 46, padding_x: 18, align: "center", justify: "between" }, [
    box({ axis: "horizontal", gap: 6 }, [{ type: "text", value: "Page" }]),
    { type: "action_button", id: "back", icon: "x", service: "test.ui", action_id: "back" },
  ]);
  const pane = { type: "scroll", id: "pane", style: { axis: "vertical", flex_grow: 1, padding_x: 32 }, children: [{ type: "text", value: "Body" }] };
  const split = box({ axis: "horizontal", flex_grow: 1 }, [nav, pane]);
  const page = box({ axis: "vertical", flex_grow: 1, full_height: true }, topbar ? [header, split] : [split]);
  return { header, nav, pane, split, page };
}

/** @param {any} lead @param {any} page */
function shell(lead, page) {
  const stage = box({ axis: "vertical", flex_grow: 1, full_height: true }, [page]);
  const root = box({ axis: "horizontal", full_height: true }, [lead, stage]);
  return { stage, root };
}

const sidebar = () => box({ axis: "vertical", width: 252, full_height: true }, [item("side-a"), item("side-b")]);

/** @param {any} root @param {number} width */
async function mount(root, width) {
  const { win, doc } = installFakeDom({ width, height: 844 });
  const transport = fakeTransport({ surfaces: [], theme: { mode: "dark" }, keybindings: [], root });
  const el = doc.createElement("div");
  doc.body.appendChild(el);
  const app = boot(/** @type {any} */ (transport), { root: el, window: /** @type {any} */ (win) });
  await tick();
  win.flushFrames();
  return { win, el, app, transport };
}

/** @param {any} el @param {string} selector */
function click(el, selector) {
  const target = el.querySelector(selector);
  assert.ok(target, `missing ${selector}`);
  target.dispatchEvent(new FakeEvent("click", { bubbles: true, clientX: 0, clientY: 0 }));
}

/** @param {any} el */
const openDrawers = (el) => el.querySelectorAll(".n-drawer").filter((/** @type {any} */ d) => d.classList.contains("is-open"));

test("drawers: both left drawers open on their own and close when an item is tapped", async () => {
  const view = pageView();
  const { root } = shell(sidebar(), view.page);
  const { win, el, app, transport } = await mount(root, 390);

  const drawers = el.querySelectorAll(".n-drawer");
  assert.equal(drawers.length, 2);
  assert.ok(el.querySelector(".n-topbar .n-drawer-toggle-left"));
  assert.ok(el.querySelector(".n-topbar .n-drawer-toggle-inner"));
  assert.equal(el.querySelector(".n-topbar .n-drawer-toggle-right"), null);
  assert.ok(el.querySelector(".n-topbar-split"));
  assert.equal(el.querySelector(".n-drawer-fab"), null);

  click(el, ".n-drawer-toggle-inner");
  win.flushFrames();
  assert.deepEqual(openDrawers(el), [drawers[1]]);
  assert.equal(el.querySelector(".n-drawer-toggle-inner").getAttribute("aria-expanded"), "true");
  assert.ok(el.querySelectorAll(".n-drawer-backdrop").some((/** @type {any} */ b) => b.classList.contains("is-open")));

  click(drawers[1], ".n-li");
  win.flushFrames();
  await tick();
  assert.deepEqual(openDrawers(el), []);
  assert.equal(transport.actions.at(-1)?.surface_id, "nav-a");

  click(el, ".n-drawer-toggle-left");
  win.flushFrames();
  assert.deepEqual(openDrawers(el), [drawers[0]]);

  click(el, ".n-drawer-toggle-inner");
  win.flushFrames();
  assert.deepEqual(openDrawers(el), [drawers[1]]);

  click(el, ".n-drawer-toggle-left");
  win.flushFrames();
  click(drawers[0], ".n-li");
  win.flushFrames();
  await tick();
  assert.deepEqual(openDrawers(el), []);
  assert.equal(transport.actions.at(-1)?.surface_id, "side-a");
  app.destroy();
});
