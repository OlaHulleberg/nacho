import { test } from "node:test";
import assert from "node:assert/strict";
import { boot } from "../app.js";
import { FakeEvent, installFakeDom } from "./fake-dom.js";
import { fakeTransport, tick } from "./harness.js";

const item = (label, active = false) => ({ id: label, label, active, service: "ui", action_id: "choose" });
const choices = [
  { ...item("One", true), group: "First", pin: { action_id: "pin" } },
  { ...item("Two"), group: "Second", pin: { action_id: "pin", pinned: true }, detail: { tags: ["fast"] } },
];

async function mount(width = 375, items = choices) {
  const { win, doc } = installFakeDom({ width });
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const transport = fakeTransport({ root: {
    type: "dropdown", id: "choices", label: "One", items,
    header_action: { id: "reload", tooltip: "Refresh", action_id: "reload", keep_open: true },
    rail_actions: [{ id: "configure", tooltip: "Configure", action_id: "configure" }],
    side_panel: { title: "Options", items: [item("High", true), { ...item("Low"), disabled: true }] },
  } });
  const app = boot(transport, { root, window: win });
  const find = (selector) => root.querySelector(selector);
  const click = (selector) => {
    find(selector).click();
    win.flushFrames();
  };
  await tick();
  win.flushFrames();
  click(".n-dd-trigger");
  return { win, doc, app, transport, find, click };
}

test("phone picker keeps the keyboard closed until search and preserves filters across settings", async () => {
  const { win, doc, app, transport, find, click } = await mount();
  assert.equal(find(".n-dd-trigger").getAttribute("aria-haspopup"), "dialog");
  assert.equal(doc.activeElement, find(".n-picker"));
  assert.equal(find(".n-menu-label").textContent, "Two");
  assert.equal(find(".n-picker-filters").textContent, "AllFirstSecond");
  const input = find(".n-menu-search-input");
  input.value = "fast";
  input.dispatchEvent(new FakeEvent("input"));
  win.flushFrames();
  click('.n-picker-filters [aria-pressed="false"]');
  assert.ok(find(".n-menu-empty"));
  click(".n-menu-search button");
  assert.equal(input.value, "");
  assert.equal(doc.activeElement, input);
  assert.equal(find(".n-menu-label").textContent, "One");
  click(".n-menu-pin");
  assert.equal(transport.actions.at(-1).surface_id, "pin-One");
  click(".n-picker-current");
  assert.ok(find(".n-menu-main").hasAttribute("hidden"));
  assert.ok(find(".n-picker-settings button[disabled]"));
  click(".n-picker-settings button");
  assert.equal(transport.actions.at(-1).surface_id, "High");
  click(".n-picker-current");
  assert.equal(find(".n-menu-count").textContent, "1");
  click(".n-picker-choice");
  assert.equal(transport.actions.at(-1).surface_id, "One");
  assert.equal(find(".n-menu-layer"), null);
  app.destroy();
});

test("pinned choices keep their source, badge and subtitle when grouped together", async () => {
  const { app, find, click } = await mount(320, [
    { ...choices[1], subgroup: "Local", badge: "v2", subtitle: "Fast" },
  ]);
  assert.equal(find(".n-picker-choice .n-menu-badge").textContent, "v2");
  assert.equal(find(".n-picker-choice .n-menu-sub").textContent, "Fast · Local");
  assert.equal(find(".n-picker-current .n-dd-trigger-sub").textContent, "High");
  click(".n-picker-current");
  assert.equal(find(".n-picker-settings .n-menu-side-sub").textContent, "One");
  click(".n-picker-current");
  assert.equal(find(".n-picker-choice .n-menu-label").textContent, "Two");
  app.destroy();
});

test("a phone can browse past the initial limit, refresh in place, and dismiss explicitly", async () => {
  const items = Array.from({ length: 101 }, (_, i) => ({ ...choices[0], id: String(i), active: false }));
  const { app, find, click, transport } = await mount(320, items);
  click(".n-picker-more");
  assert.equal(find(".n-picker-more"), null);
  assert.equal(find(".n-menu-list").querySelectorAll(".n-picker-choice").length, items.length);
  click('[aria-label="Refresh"]');
  assert.equal(transport.actions.at(-1).action_id, "reload");
  click('[aria-label="Close"]');
  assert.equal(find(".n-menu-layer"), null);
  click(".n-dd-trigger");
  click('[aria-label="Configure"]');
  assert.equal(transport.actions.at(-1).action_id, "configure");
  assert.equal(find(".n-menu-layer"), null);
  app.destroy();
});

test("desktop keeps its anchored split menu; ordinary phone dropdowns keep their sheet", async () => {
  const desktop = await mount(768);
  assert.equal(desktop.find(".n-picker"), null);
  assert.ok(desktop.find(".n-menu-split .n-rail"));
  assert.ok(desktop.find(".n-menu-side"));
  desktop.app.destroy();
  const phone = await mount(375, [item("A"), item("B")]);
  assert.equal(phone.find(".n-picker"), null);
  assert.ok(phone.find(".n-sheet .n-menu-split"));
  phone.app.destroy();
});
