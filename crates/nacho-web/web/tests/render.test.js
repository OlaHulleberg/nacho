import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

import { FakeEvent, installFakeDom } from "./fake-dom.js";
import { h, memo } from "../render/h.js";
import { patchChildren } from "../render/index.js";
import { boot } from "../app.js";
import { fakeTransport, tick } from "./harness.js";

const fixture = JSON.parse(readFileSync(new URL("./fixtures/snapshot.json", import.meta.url), "utf8"));

/** @param {any} node @param {Set<string>} out */
function collectTypes(node, out) {
  if (!node || typeof node !== "object") return out;
  if (Array.isArray(node)) {
    for (const item of node) collectTypes(item, out);
    return out;
  }
  if (typeof node.type === "string") out.add(node.type);
  for (const value of Object.values(node)) collectTypes(value, out);
  return out;
}

const VARIANTS = [
  "box", "clickable", "scroll", "overlay", "split_pane", "spacer", "column", "row", "grid", "spinner",
  "dropdown", "card", "text", "selectable_text", "rich_text", "markdown", "icon", "image", "avatar",
  "status_dot", "code", "diff_view", "badge", "action_button", "list_item", "toggle_switch",
  "collapsible", "text_input", "composer", "image_gallery", "key_value", "progress", "canvas", "window_controls", "divider",
];

test("fixture covers every UiNode variant", () => {
  const types = collectTypes(fixture.root, new Set());
  for (const variant of VARIANTS) assert.ok(types.has(variant), `fixture is missing ${variant}`);
  assert.equal(VARIANTS.length, 35);
});

test("keyed patching keeps element identity across reorders and text updates", () => {
  const { doc } = installFakeDom();
  const root = doc.createElement("div");
  patchChildren(root, [h("ul", null, [h("li", { key: "a" }, "A"), h("li", { key: "b" }, "B"), h("li", { key: "c" }, "C")])]);
  const list = root.childNodes[0];
  const [a, b, c] = list.childNodes;
  patchChildren(root, [h("ul", { class: "x" }, [h("li", { key: "c" }, "C2"), h("li", { key: "a" }, "A")])]);
  assert.equal(root.childNodes[0], list);
  assert.equal(list.getAttribute("class"), "x");
  assert.deepEqual(list.childNodes, [c, a]);
  assert.equal(c.textContent, "C2");
  assert.equal(b.parentNode, null);
});

test("patching preserves focused inputs and swaps event handlers without rebinding", () => {
  const { doc } = installFakeDom();
  const root = doc.createElement("div");
  let clicks = "";
  patchChildren(root, [h("input", { key: "i", type: "text" }), h("button", { on: { click: () => (clicks += "1") } }, "go")]);
  const input = root.childNodes[0];
  input.value = "typed";
  input.focus();
  const button = root.childNodes[1];
  button.click();
  patchChildren(root, [h("input", { key: "i", type: "text", placeholder: "p" }), h("button", { on: { click: () => (clicks += "2") } }, "go")]);
  assert.equal(root.childNodes[0], input);
  assert.equal(input.value, "typed");
  assert.equal(doc.activeElement, input);
  assert.equal(root.childNodes[1], button);
  button.click();
  assert.equal(clicks, "12");
  assert.equal(button.listeners.get("click").size, 1);
});

test("memo nodes skip re-rendering when deps are unchanged", () => {
  const { doc } = installFakeDom();
  const root = doc.createElement("div");
  let renders = 0;
  const view = (dep) => memo("m", [dep], () => {
    renders += 1;
    return h("p", null, String(dep.n));
  });
  patchChildren(root, [view({ n: 1 })]);
  const p = root.childNodes[0];
  patchChildren(root, [view({ n: 1 })]);
  assert.equal(renders, 1);
  patchChildren(root, [view({ n: 2 })]);
  assert.equal(renders, 2);
  assert.equal(root.childNodes[0], p);
  assert.equal(p.textContent, "2");
});


/** @param {any} el @param {string} text */
function findByText(el, text) {
  if (el.textContent === text && el.tagName) return el;
  for (const child of el.children ?? []) {
    const found = findByText(child, text);
    if (found) return found;
  }
  return null;
}

test("boot renders the fixture snapshot at desktop width", async () => {
  const { win, doc } = installFakeDom({ width: 1280 });
  const transport = fakeTransport(fixture);
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const app = boot(/** @type {any} */ (transport), { root, window: /** @type {any} */ (win) });
  await tick();
  win.flushFrames();
  const appEl = root.querySelector(".n-app");
  assert.ok(appEl);
  assert.ok(root.querySelector(".n-composer"));
  assert.ok(root.querySelector(".n-markdown"));
  assert.ok(root.querySelector(".n-diff"));
  assert.ok(root.querySelector(".n-li.is-active"));
  assert.ok(root.querySelector(".n-overlay.is-dim"));
  assert.ok(root.querySelector(".n-split"));
  assert.ok(root.querySelector(".n-switch"));
  assert.equal(root.querySelector(".n-drawer"), null);
  assert.equal(doc.documentElement.style.getPropertyValue("--nacho-accent"), "#5B76FF");
  assert.ok(findByText(root, "Are you sure?"));
  app.destroy();
});

test("boot promotes side panels to drawers on a phone", async () => {
  const { win, doc } = installFakeDom({ width: 390, height: 800 });
  const transport = fakeTransport(fixture);
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const app = boot(/** @type {any} */ (transport), { root, window: /** @type {any} */ (win) });
  await tick();
  win.flushFrames();
  const drawers = root.querySelectorAll(".n-drawer");
  assert.equal(drawers.length, 2);
  assert.ok(root.querySelector(".n-topbar .n-drawer-toggle-left"));
  assert.ok(root.querySelector(".n-topbar .n-drawer-toggle-right"));
  assert.equal(root.querySelector(".n-drawer-fab"), null);
  const toggle = root.querySelector(".n-drawer-toggle-left");
  toggle.dispatchEvent(new FakeEvent("click", { bubbles: true }));
  win.flushFrames();
  assert.ok(root.querySelector(".n-drawer-left").classList.contains("is-open"));
  app.destroy();
});

test("list item clicks dispatch the action and refresh the snapshot", async () => {
  const { win, doc } = installFakeDom({ width: 1280 });
  const transport = fakeTransport(fixture);
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const app = boot(/** @type {any} */ (transport), { root, window: /** @type {any} */ (win) });
  await tick();
  win.flushFrames();
  const before = transport.fetches;
  const item = root.querySelector(".n-li.is-active");
  item.dispatchEvent(new FakeEvent("click", { bubbles: true, clientX: 0, clientY: 0 }));
  await tick();
  await tick();
  assert.equal(transport.actions.length, 1);
  assert.deepEqual(transport.actions[0], { surface_id: "item-1", plugin_id: "", service: "fixture.ui", action_id: "open", payload: { id: 1 } });
  assert.ok(transport.fetches > before);
  app.destroy();
});

test("composer send collects the field text and clears it", async () => {
  const { win, doc } = installFakeDom({ width: 1280 });
  const transport = fakeTransport(fixture);
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const app = boot(/** @type {any} */ (transport), { root, window: /** @type {any} */ (win) });
  await tick();
  win.flushFrames();
  const area = root.querySelector(".n-composer-input");
  assert.ok(area);
  area.value = "hello";
  area.dispatchEvent(new FakeEvent("input", { bubbles: true }));
  win.flushFrames();
  const send = root.querySelector(".n-btn-circle-send");
  assert.ok(send);
  send.dispatchEvent(new FakeEvent("click", { bubbles: true }));
  await tick();
  await tick();
  const sent = transport.actions.find((action) => action.action_id === "send");
  assert.ok(sent, "send action dispatched");
  assert.deepEqual(sent.payload, { fields: { "fixture.composer": "hello" } });
  win.flushFrames();
  assert.equal(app.state.fields.get("fixture.composer")?.value ?? "", "");
  app.destroy();
});

test("global keybindings dispatch outside inputs", async () => {
  const { win, doc } = installFakeDom({ width: 1280 });
  const transport = fakeTransport(fixture);
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const app = boot(/** @type {any} */ (transport), { root, window: /** @type {any} */ (win) });
  await tick();
  win.flushFrames();
  win.dispatchEvent(new FakeEvent("keydown", { key: "/", ctrlKey: false, altKey: false, shiftKey: false, metaKey: false }));
  await tick();
  assert.equal(transport.actions.at(-1)?.action_id, "focus_search");
  app.destroy();
});

test("enter in the composer submits text and keeps shift+enter for new lines", async () => {
  const { win, doc } = installFakeDom({ width: 1280 });
  const transport = fakeTransport(fixture);
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const app = boot(/** @type {any} */ (transport), { root, window: /** @type {any} */ (win) });
  await tick();
  win.flushFrames();
  const area = root.querySelector(".n-composer-input");
  area.value = "line";
  area.dispatchEvent(new FakeEvent("input", { bubbles: true }));
  const shifted = new FakeEvent("keydown", { key: "Enter", shiftKey: true, bubbles: true });
  area.dispatchEvent(shifted);
  assert.equal(shifted.defaultPrevented, false);
  assert.equal(transport.actions.length, 0);
  area.dispatchEvent(new FakeEvent("keydown", { key: "Enter", shiftKey: false, bubbles: true }));
  await tick();
  await tick();
  assert.deepEqual(transport.actions[0], { surface_id: "fixture.composer", plugin_id: "", service: "fixture.ui", action_id: "send", payload: { text: "line" } });
  app.destroy();
});

test("composer submit bindings route enter and tab to their targets", async () => {
  const { win, doc } = installFakeDom({ width: 1280 });
  const snapshot = {
    root: {
      type: "composer",
      field_id: "prompt",
      placeholder: "Write a follow-up",
      service: "svc.chat",
      plugin_id: "demo.chat",
      action_id: "send_prompt",
      submit_bindings: [
        {
          chord: "Enter",
          label: "Interrupt",
          target: { service: "svc.chat", plugin_id: "demo.chat", action_id: "send_prompt", payload: { followup_mode: "interrupt" } },
        },
        {
          chord: "Tab",
          label: "Queue",
          target: { service: "svc.chat", plugin_id: "demo.chat", action_id: "send_prompt", payload: { followup_mode: "queue" } },
        },
      ],
    },
  };
  const transport = fakeTransport(snapshot);
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const app = boot(/** @type {any} */ (transport), { root, window: /** @type {any} */ (win) });
  await tick();
  win.flushFrames();
  const area = root.querySelector(".n-composer-input");
  const emptyTab = new FakeEvent("keydown", { key: "Tab", bubbles: true });
  area.dispatchEvent(emptyTab);
  assert.equal(emptyTab.defaultPrevented, false);
  assert.equal(transport.actions.length, 0);
  area.value = "first";
  area.dispatchEvent(new FakeEvent("input", { bubbles: true }));
  const tab = new FakeEvent("keydown", { key: "Tab", bubbles: true });
  area.dispatchEvent(tab);
  assert.equal(tab.defaultPrevented, true);
  await tick();
  await tick();
  assert.deepEqual(transport.actions[0], {
    surface_id: "prompt",
    plugin_id: "demo.chat",
    service: "svc.chat",
    action_id: "send_prompt",
    payload: { followup_mode: "queue", text: "first" },
  });
  win.flushFrames();
  area.value = "second";
  area.dispatchEvent(new FakeEvent("input", { bubbles: true }));
  area.dispatchEvent(new FakeEvent("keydown", { key: "Enter", bubbles: true }));
  await tick();
  await tick();
  assert.equal(transport.actions[1]?.payload.followup_mode, "interrupt");
  assert.equal(transport.actions[1]?.payload.text, "second");
  app.destroy();
});

test("styled input delivers change and submit separately and keeps masked fields private", async () => {
  const { win, doc } = installFakeDom();
  const field = (masked) => ({
    type: "box", style: { change_action: "filter", font_family: "serif", italic: true },
    children: [{ type: "text_input", field_id: masked ? "secret" : "query", service: "ui", submit_action: "accept", masked }],
  });
  const transport = fakeTransport({ root: { type: "column", children: [field(false), field(true)] } });
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const app = boot(transport, { root, window: win });
  await tick();
  win.flushFrames();
  const [query, secret] = root.querySelectorAll(".n-input-field");
  query.value = "sample";
  query.dispatchEvent(new FakeEvent("input", { bubbles: true }));
  secret.value = "private";
  secret.dispatchEvent(new FakeEvent("input", { bubbles: true }));
  query.dispatchEvent(new FakeEvent("keydown", { key: "Enter", bubbles: true }));
  assert.deepEqual(transport.actions.map((a) => a.action_id), ["filter", "accept"]);
  assert.equal(transport.actions[0].payload.fields.query, "sample");
  assert.equal(root.querySelector(".n-serif").style.getPropertyValue("font-style"), "italic");
  app.destroy();
});

test("standard dropdown keeps secondary text separate and the full caption accessible", async () => {
  const { win, doc } = installFakeDom();
  const picker = { type: "dropdown", id: "picker", variant: "ghost", label: "Alpha", subtitle: "Max Harness" };
  const plain = { ...picker, id: "plain", subtitle: null };
  const transport = fakeTransport({ root: { type: "row", children: [picker, plain] } });
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const app = boot(transport, { root, window: win });
  await tick();
  win.flushFrames();

  const [trigger, other] = root.querySelectorAll(".n-dd-trigger");
  assert.equal(trigger.querySelector(".n-truncate").textContent, "Alpha");
  assert.equal(trigger.querySelector(".n-dd-trigger-sub").textContent, "Max Harness");
  assert.equal(trigger.getAttribute("title"), "Alpha Max Harness");
  assert.equal(trigger.getAttribute("aria-label"), "Alpha Max Harness");
  assert.equal(other.querySelector(".n-dd-trigger-sub"), null);
  assert.equal(other.getAttribute("title"), "Alpha");
  app.destroy();
});

test("dropdown header_action keeps menu open while spinning and rail_actions pin to rail", async () => {
  const { win, doc } = installFakeDom({ width: 1280 });
  /** @type {(() => void) | null} */
  let finishRefresh = null;
  const snapshot = {
    root: {
      type: "dropdown",
      id: "picker-dd",
      label: "Alpha",
      search_placeholder: "Search…",
      header_action: {
        id: "picker-refresh",
        icon: "refresh-cw",
        tooltip: "Refresh items",
        spin_while_pending: true,
        keep_open: true,
        service: "fixture.ui",
        plugin_id: "fixture.plugin",
        action_id: "refresh",
        payload: { group: "One" },
      },
      rail_actions: [
        {
          id: "picker-configure",
          icon: "sliders-horizontal",
          tooltip: "Configure",
          spin_while_pending: false,
          keep_open: false,
          service: "fixture.shell",
          plugin_id: "fixture.plugin",
          action_id: "open_settings",
          payload: { tab: "main" },
        },
      ],
      items: [
        { id: "i1", label: "Alpha", group: "One", active: true, service: "fixture.ui", action_id: "select" },
        { id: "i2", label: "Beta", group: "Two", service: "fixture.ui", action_id: "select" },
      ],
    },
  };
  const base = fakeTransport(snapshot);
  const transport = {
    ...base,
    /** @param {any} req */
    dispatchAction: (req) => {
      base.actions.push(req);
      if (req.action_id === "refresh") {
        return new Promise((resolve) => {
          finishRefresh = () => resolve({ ok: true, message: null, data: null });
        });
      }
      return Promise.resolve({ ok: true, message: null, data: null });
    },
  };
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const app = boot(/** @type {any} */ (transport), { root, window: /** @type {any} */ (win) });
  await tick();
  win.flushFrames();

  const trigger = root.querySelector('[data-dd-trigger="picker-dd"]');
  assert.ok(trigger);
  trigger.dispatchEvent(new FakeEvent("click", { bubbles: true }));
  win.flushFrames();

  const headerBtn = root.querySelector(".n-menu-search .n-menu-header-btn");
  const railBtn = root.querySelector(".n-rail .n-rail-actions .n-rail-action");
  assert.ok(headerBtn);
  assert.ok(railBtn);
  assert.equal(root.querySelector(".n-menu-footer"), null);

  headerBtn.dispatchEvent(new FakeEvent("click", { bubbles: true }));
  win.flushFrames();
  assert.equal(app.state.dropdown?.id, "picker-dd");
  assert.equal(app.state.pendingActions.has("picker-refresh"), true);
  assert.equal(headerBtn.classList.contains("is-spinning"), true);
  assert.equal(base.actions.length, 1);

  headerBtn.dispatchEvent(new FakeEvent("click", { bubbles: true }));
  assert.equal(base.actions.length, 1);

  assert.ok(finishRefresh);
  finishRefresh();
  await tick();
  await tick();
  win.flushFrames();
  assert.equal(app.state.pendingActions.has("picker-refresh"), false);
  assert.equal(app.state.dropdown?.id, "picker-dd");
  assert.equal(root.querySelector(".n-menu-header-btn").classList.contains("is-spinning"), false);

  const railBtnAfter = root.querySelector(".n-rail .n-rail-actions .n-rail-action");
  railBtnAfter.dispatchEvent(new FakeEvent("click", { bubbles: true }));
  await tick();
  win.flushFrames();
  assert.equal(app.state.dropdown, null);
  assert.equal(base.actions.at(-1)?.action_id, "open_settings");
  app.destroy();
});

test("dropdown falls back to footer rows for rail_actions when no rail is present", async () => {
  const { win, doc } = installFakeDom({ width: 1280 });
  const transport = fakeTransport({
    root: {
      type: "dropdown",
      id: "empty-dd",
      label: "Empty",
      search_placeholder: "Search…",
      rail_actions: [
        {
          id: "empty-configure",
          icon: "sliders-horizontal",
          tooltip: "Configure items",
          spin_while_pending: false,
          keep_open: false,
          service: "fixture.shell",
          action_id: "open_settings",
          payload: {},
        },
      ],
      items: [],
    },
  });
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const app = boot(/** @type {any} */ (transport), { root, window: /** @type {any} */ (win) });
  await tick();
  win.flushFrames();

  root.querySelector('[data-dd-trigger="empty-dd"]').dispatchEvent(new FakeEvent("click", { bubbles: true }));
  win.flushFrames();
  assert.equal(root.querySelector(".n-rail"), null);
  const fallback = root.querySelector(".n-menu-footer .n-menu-fallback-action");
  assert.ok(fallback);
  assert.equal(fallback.textContent, "Configure items");
  fallback.dispatchEvent(new FakeEvent("click", { bubbles: true }));
  await tick();
  win.flushFrames();
  assert.equal(app.state.dropdown, null);
  assert.equal(transport.actions.at(-1)?.action_id, "open_settings");
  app.destroy();
});

test("dropdown on_open_action dispatches once on closed-to-open without closing menu", async () => {
  const { win, doc } = installFakeDom({ width: 1280 });
  /** @type {(() => void) | null} */
  let finishSync = null;
  const snapshot = {
    root: {
      type: "dropdown",
      id: "auto-dd",
      label: "Alpha",
      on_open_action: {
        id: "auto-sync",
        icon: "refresh-cw",
        tooltip: "Sync items",
        spin_while_pending: false,
        keep_open: true,
        service: "fixture.ui",
        plugin_id: "fixture.plugin",
        action_id: "sync_stale",
        payload: {},
      },
      items: [{ id: "i1", label: "Alpha", active: true, service: "fixture.ui", action_id: "select" }],
    },
  };
  const base = fakeTransport(snapshot);
  let snapshotFetches = 0;
  const transport = {
    ...base,
    fetchSnapshot: async () => {
      snapshotFetches += 1;
      return base.fetchSnapshot();
    },
    /** @param {any} req */
    dispatchAction: (req) => {
      base.actions.push(req);
      if (req.action_id === "sync_stale") {
        return new Promise((resolve) => {
          finishSync = () => resolve({ ok: true, message: null, data: { changed: false } });
        });
      }
      return Promise.resolve({ ok: true, message: null, data: null });
    },
  };
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const app = boot(/** @type {any} */ (transport), { root, window: /** @type {any} */ (win) });
  await tick();
  win.flushFrames();
  const fetchesBeforeOpen = snapshotFetches;

  const trigger = root.querySelector('[data-dd-trigger="auto-dd"]');
  assert.ok(trigger);
  trigger.dispatchEvent(new FakeEvent("click", { bubbles: true }));
  win.flushFrames();
  assert.equal(app.state.dropdown?.id, "auto-dd");
  assert.equal(base.actions.length, 1);
  assert.equal(base.actions[0].action_id, "sync_stale");

  trigger.dispatchEvent(new FakeEvent("click", { bubbles: true }));
  win.flushFrames();
  assert.equal(app.state.dropdown, null);
  assert.equal(base.actions.length, 1);

  trigger.dispatchEvent(new FakeEvent("click", { bubbles: true }));
  win.flushFrames();
  assert.equal(app.state.dropdown?.id, "auto-dd");
  assert.equal(base.actions.length, 1);

  assert.ok(finishSync);
  finishSync();
  await tick();
  await tick();
  win.flushFrames();
  assert.equal(app.state.dropdown?.id, "auto-dd");
  assert.equal(app.state.pendingActions.has("auto-sync"), false);
  assert.equal(snapshotFetches, fetchesBeforeOpen);
  app.destroy();
});

test("dropdown defaults to All rail tab and pins items to top in All and per-group tabs", async () => {
  const { win, doc } = installFakeDom({ width: 1280 });
  const transport = fakeTransport({
    root: {
      type: "dropdown",
      id: "picker-dd",
      label: "Alpha One",
      search_placeholder: "Search items…",
      items: [
        { id: "a1", label: "Alpha One", group: "GroupA", group_icon: "terminal", active: true, service: "fixture.ui", action_id: "select", pin: { pinned: false, action_id: "pin" } },
        { id: "a2", label: "Alpha Two", group: "GroupA", group_icon: "terminal", service: "fixture.ui", action_id: "select", pin: { pinned: true, action_id: "pin" } },
        { id: "b1", label: "Beta One", group: "GroupB", group_icon: "sparkles", service: "fixture.ui", action_id: "select", pin: { pinned: false, action_id: "pin" } },
        { id: "b2", label: "Beta Two", group: "GroupB", group_icon: "sparkles", service: "fixture.ui", action_id: "select", pin: { pinned: true, action_id: "pin" } },
      ],
    },
  });
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const app = boot(/** @type {any} */ (transport), { root, window: /** @type {any} */ (win) });
  await tick();
  win.flushFrames();

  root.querySelector('[data-dd-trigger="picker-dd"]').dispatchEvent(new FakeEvent("click", { bubbles: true }));
  win.flushFrames();

  const railTabs = root.querySelectorAll(".n-rail .n-rail-tab");
  assert.deepEqual(railTabs.map((el) => el.getAttribute("title")), ["All", "GroupA", "GroupB"]);
  assert.equal(railTabs[0].classList.contains("is-active"), true);

  const allGroups = root.querySelectorAll(".n-menu-list .n-menu-group").map((el) => el.textContent);
  assert.deepEqual(allGroups, ["Pinned", "GroupA", "GroupB"]);
  const allLabels = root.querySelectorAll(".n-menu-list .n-menu-item .n-menu-label").map((el) => el.textContent);
  assert.deepEqual(allLabels, ["Alpha Two", "Beta Two", "Alpha One", "Beta One"]);
  assert.equal(root.querySelector(".n-menu-count").textContent, "4");

  railTabs[1].dispatchEvent(new FakeEvent("click", { bubbles: true }));
  win.flushFrames();
  const groupAGroups = root.querySelectorAll(".n-menu-list .n-menu-group").map((el) => el.textContent);
  assert.deepEqual(groupAGroups, ["Pinned", "GroupA"]);
  const groupALabels = root.querySelectorAll(".n-menu-list .n-menu-item .n-menu-label").map((el) => el.textContent);
  assert.deepEqual(groupALabels, ["Alpha Two", "Alpha One"]);
  assert.equal(root.querySelector(".n-menu-count").textContent, "2");
  app.destroy();
});

test("action_button with loading=true renders spinning disabled state and update_all_plugins streams live events", async () => {
  const { win, doc } = installFakeDom({ width: 1280 });
  /** @type {(() => void) | null} */
  let finishUpdateAll = null;
  let step = 0;
  const snapshots = [
    {
      version: 1,
      root: {
        type: "column",
        children: [
          {
            type: "action_button",
            id: "repos-update-all",
            label: "Update all",
            icon: "download",
            variant: "primary",
            service: "service.ui.conversation",
            action_id: "update_all_plugins",
          },
          {
            type: "action_button",
            id: "repo-update-a",
            label: "Update v0.2.0",
            icon: "download",
            variant: "primary",
            service: "service.ui.conversation",
            action_id: "install_repo_plugin",
          },
          {
            type: "action_button",
            id: "repo-update-b",
            label: "Update v0.2.0",
            icon: "download",
            variant: "primary",
            service: "service.ui.conversation",
            action_id: "install_repo_plugin",
          },
        ],
      },
    },
    {
      version: 2,
      root: {
        type: "column",
        children: [
          {
            type: "action_button",
            id: "repos-update-all",
            label: "Update all",
            icon: "download",
            variant: "primary",
            service: "service.ui.conversation",
            action_id: "update_all_plugins",
            loading: true,
          },
          {
            type: "action_button",
            id: "repo-update-a",
            label: "Update v0.2.0",
            icon: "download",
            variant: "primary",
            service: "service.ui.conversation",
            action_id: "install_repo_plugin",
            loading: true,
          },
          {
            type: "action_button",
            id: "repo-update-b",
            label: "Update v0.2.0",
            icon: "download",
            variant: "primary",
            service: "service.ui.conversation",
            action_id: "install_repo_plugin",
            loading: true,
          },
        ],
      },
    },
    {
      version: 3,
      root: {
        type: "column",
        children: [
          {
            type: "action_button",
            id: "repos-update-all",
            label: "Update all",
            icon: "download",
            variant: "primary",
            service: "service.ui.conversation",
            action_id: "update_all_plugins",
            loading: true,
          },
          {
            type: "action_button",
            id: "repo-update-b",
            label: "Update v0.2.0",
            icon: "download",
            variant: "primary",
            service: "service.ui.conversation",
            action_id: "install_repo_plugin",
            loading: true,
          },
        ],
      },
    },
  ];
  const base = fakeTransport(snapshots[0]);
  const transport = {
    ...base,
    fetchSnapshot: async () => snapshots[step],
    fetchUpdate: async () => ({ kind: "snapshot", snapshot: snapshots[step] }),
    dispatchAction: async (req) => {
      base.actions.push(req);
      await new Promise((resolve) => {
        finishUpdateAll = () => resolve(undefined);
      });
      return { ok: true, message: "Updated plugins live." };
    },
  };
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const app = boot(/** @type {any} */ (transport), { root, window: /** @type {any} */ (win) });
  await tick();
  win.flushFrames();

  const initialButtons = root.querySelectorAll("button.n-btn");
  assert.equal(initialButtons.length, 3);
  assert.equal(initialButtons[1].classList.contains("is-pending"), false);

  initialButtons[0].dispatchEvent(new FakeEvent("click", { bubbles: true }));
  win.flushFrames();
  assert.equal(base.actions.length, 1);

  step = 1;
  base.hooks.onEvent?.();
  await tick();
  await tick();
  win.flushFrames();

  const spinningButtons = root.querySelectorAll("button.n-btn");
  assert.equal(spinningButtons.length, 3);
  for (const btn of spinningButtons) {
    assert.equal(btn.classList.contains("is-pending"), true);
    assert.equal(btn.getAttribute("aria-busy"), "true");
    assert.equal(btn.getAttribute("disabled"), "");
  }

  step = 2;
  base.hooks.onEvent?.();
  await new Promise((resolve) => setTimeout(resolve, 50));
  await tick();
  win.flushFrames();

  const remainingButtons = root.querySelectorAll("button.n-btn");
  assert.equal(remainingButtons.length, 2);
  assert.equal(remainingButtons[1].classList.contains("is-pending"), true);

  assert.ok(finishUpdateAll);
  finishUpdateAll();
  await tick();
  await tick();
  win.flushFrames();
  app.destroy();
});

test("compact progress keeps its marker, accessible name and custom fill across updates", async () => {
  const { win, doc } = installFakeDom({ width: 1280 });
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const progress = { type: "progress", value: 60, max: 100, marker: 0, color: "#879FDC", compact: true, label: "Remaining" };
  const transport = fakeTransport({ root: progress });
  const app = boot(/** @type {any} */ (transport), { root, window: /** @type {any} */ (win) });
  await tick();
  win.flushFrames();
  const track = root.querySelector(".n-progress-track");
  assert.equal(track.getAttribute("aria-label"), "Remaining");
  assert.equal(track.style.getPropertyValue("--n-fill"), "#879FDC");
  assert.equal(root.querySelector(".n-progress-fill").style.getPropertyValue("width"), "60%");
  assert.equal(root.querySelector(".n-progress-marker").style.getPropertyValue("left"), "0%");
  progress.max = 0;
  transport.hooks.onEvent?.();
  await tick();
  win.flushFrames();
  await tick();
  win.flushFrames();
  assert.equal(root.querySelector(".n-progress-marker"), null);
  assert.equal(root.querySelector(".n-progress-fill").style.getPropertyValue("width"), "0%");
  app.destroy();
});

test("an empty snapshot cannot replace a working view", async () => {
  const { win, doc } = installFakeDom({ width: 1280 });
  const data = structuredClone(fixture);
  const transport = fakeTransport(data);
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const app = boot(/** @type {any} */ (transport), { root, window: /** @type {any} */ (win) });
  await tick();
  win.flushFrames();
  const composer = root.querySelector(".n-composer");
  assert.ok(composer);
  data.root = null;
  await app.refresh();
  win.flushFrames();
  assert.equal(root.querySelector(".n-composer"), composer);
  app.destroy();
});

test("dropdown details follow pointer, keyboard and filtered results without dispatching", async () => {
  const { win, doc } = installFakeDom({ width: 1280 });
  const label = "Shared prefix with a long title ending in Blue";
  const transport = fakeTransport({
    root: {
      type: "dropdown", id: "details", label: "Pick", search_placeholder: "Find", placement: "top",
      items: [
        { id: "one", label: "Plain", active: true },
        { id: "two", label, group: "Shelf", subgroup: "Set", badge: "New", detail: { identifier: "item-42", tags: ["Large"], description: "A description" } },
        { id: "three", label: "Green", detail: { identifier: "Green" } },
      ],
    },
  });
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const app = boot(/** @type {any} */ (transport), { root, window: /** @type {any} */ (win) });
  await tick();
  win.flushFrames();
  root.querySelector('[data-dd-trigger="details"]').click();
  win.flushFrames();
  const search = root.querySelector(".n-menu-search-input");
  assert.equal(root.querySelector(".n-menu-detail"), null);
  root.querySelectorAll(".n-menu-item")[1].dispatchEvent(new FakeEvent("pointermove", { pointerType: "mouse" }));
  win.flushFrames();
  assert.equal(root.querySelector(".n-detail-title").textContent, label);
  assert.equal(root.querySelector(".n-detail-meta").textContent, "A description");
  assert.equal(root.querySelector(".n-menu-detail").textContent, label + "A description");
  assert.equal(root.querySelector(".n-menu-search-input"), search);
  win.dispatchEvent(new FakeEvent("keydown", { key: "ArrowDown" }));
  win.flushFrames();
  assert.equal(root.querySelector(".n-detail-title").textContent, "Green");
  assert.equal(root.querySelector(".n-detail-meta"), null);
  search.value = "42 Large";
  search.dispatchEvent(new FakeEvent("input"));
  win.flushFrames();
  assert.equal(root.querySelector(".n-detail-title").textContent, label);
  assert.equal(root.querySelectorAll(".n-menu-item").length, 1);
  assert.equal(transport.actions.length, 0);
  win.dispatchEvent(new FakeEvent("keydown", { key: "Escape" }));
  win.flushFrames();
  assert.equal(root.querySelector(".n-menu-detail"), null);
  app.destroy();
});

test("field rejection preserves the draft, announces the problem and clears on edit", async () => {
  const { win, doc } = installFakeDom();
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const transport = fakeTransport({
    root: { type: "text_input", field_id: "note", service: "ui", submit_action: "save" },
  });
  transport.dispatchAction = async () => ({ ok: false, message: "Too long", data: { invalid_field: "note" } });
  const app = boot(transport, { root, window: win });
  await tick();
  win.flushFrames();
  const field = root.querySelector(".n-input-field");
  field.value = "draft";
  field.dispatchEvent(new FakeEvent("input"));
  field.dispatchEvent(new FakeEvent("keydown", { key: "Enter" }));
  await tick();
  win.flushFrames();
  assert.equal(field.value, "draft");
  assert.equal(field.getAttribute("aria-invalid"), "true");
  assert.equal(root.querySelector(".n-input-error").textContent, "Too long");
  field.value = "new";
  field.dispatchEvent(new FakeEvent("input"));
  win.flushFrames();
  assert.equal(root.querySelector(".n-input-error"), null);
  assert.equal(root.querySelector(".n-input-field"), field);
  app.destroy();
});

test("split primary action and attached menu dispatch independently", async () => {
  const { win, doc } = installFakeDom({ width: 1280 });
  const transport = fakeTransport({
    root: {
      type: "box", style: { axis: "horizontal", gap: 0 },
      children: [
        { type: "action_button", variant: "split_primary", label: "Apply", tooltip: "This item", id: "apply", action_id: "apply_one" },
        { type: "dropdown", variant: "split_menu", label: "More options", id: "apply-menu", placement: "top",
          items: [{ id: "all", label: "Apply to all", subtitle: "Every item", action_id: "apply_all" }] },
      ],
    },
  });
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const app = boot(/** @type {any} */ (transport), { root, window: /** @type {any} */ (win) });
  await tick();
  win.flushFrames();
  const primary = root.querySelector(".n-btn-split-primary");
  assert.equal(primary.textContent, "Apply");
  primary.click();
  await tick();
  win.flushFrames();
  assert.equal(transport.actions.at(-1)?.action_id, "apply_one");
  const menu = root.querySelector(".n-btn-split-menu");
  assert.equal(menu.getAttribute("aria-label"), "More options");
  menu.click();
  win.flushFrames();
  assert.equal(transport.actions.length, 1);
  const item = root.querySelector(".n-menu-item");
  assert.ok(item.textContent.includes("Every item"));
  item.click();
  await tick();
  win.flushFrames();
  assert.equal(transport.actions.at(-1)?.action_id, "apply_all");
  assert.equal(app.state.dropdown, null);
  app.destroy();
});
