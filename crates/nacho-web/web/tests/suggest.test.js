import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

import { FakeEvent, installFakeDom } from "./fake-dom.js";
import { fakeTransport, tick } from "./harness.js";
import { boot } from "../app.js";

const fixture = JSON.parse(readFileSync(new URL("./fixtures/snapshot.json", import.meta.url), "utf8"));

/** @param {string} text */
/** @param {string} trigger @param {number} start @param {string} query */
/** @param {string} label */
/** @param {{ label: string }[]} items */
/** @param {any} node @param {(node: any) => void} visit */
function walk(node, visit) {
  if (!node || typeof node !== "object") return;
  if (Array.isArray(node)) return node.forEach((child) => walk(child, visit));
  visit(node);
  Object.values(node).forEach((child) => walk(child, visit));
}

function suggestSnapshot() {
  const snapshot = structuredClone(fixture);
  walk(snapshot, (node) => {
    if (node.type === "composer") {
      node.suggest = [
        {
          trigger: "/",
          items: [
            { label: "compact", detail: "Compact the conversation", insert: "/compact " },
            { label: "clear", insert: "/clear " },
          ],
        },
      ];
    }
  });
  return snapshot;
}

/** @param {any} area @param {string} text */
function type(area, text) {
  area.focus();
  area.value = text;
  area.selectionStart = text.length;
  area.selectionEnd = text.length;
  area.dispatchEvent(new FakeEvent("input", { bubbles: true }));
}

/** @param {any} area @param {string} key */
function press(area, key) {
  const event = new FakeEvent("keydown", { key, shiftKey: false, ctrlKey: false, metaKey: false, altKey: false, bubbles: true });
  area.dispatchEvent(event);
  return event;
}

async function bootSuggest() {
  const { win, doc } = installFakeDom({ width: 1280 });
  const transport = fakeTransport(suggestSnapshot());
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const app = boot(/** @type {any} */ (transport), { root, window: /** @type {any} */ (win) });
  await tick();
  win.flushFrames();
  const area = root.querySelector(".n-composer-input");
  assert.ok(area);
  return { win, root, app, transport, area };
}

test("suggest: arrows move the selection and enter inserts without sending", async () => {
  const { win, root, app, transport, area } = await bootSuggest();
  type(area, "/c");
  win.flushFrames();
  assert.equal(root.querySelectorAll(".n-suggest-row").length, 2);
  assert.equal(root.querySelector(".n-composer-input"), area);
  assert.ok(root.querySelector(".n-suggest-row.is-selected")?.textContent?.startsWith("compact"));
  assert.ok(press(area, "ArrowDown").defaultPrevented);
  win.flushFrames();
  assert.equal(root.querySelector(".n-suggest-row.is-selected")?.textContent, "clear");
  press(area, "ArrowDown");
  win.flushFrames();
  assert.ok(root.querySelector(".n-suggest-row.is-selected")?.textContent?.startsWith("compact"));
  press(area, "ArrowUp");
  win.flushFrames();
  assert.equal(root.querySelector(".n-suggest-row.is-selected")?.textContent, "clear");
  assert.ok(press(area, "Enter").defaultPrevented);
  await tick();
  win.flushFrames();
  assert.equal(area.value, "/clear ");
  assert.equal(area.selectionStart, 7);
  assert.equal(app.state.fields.get("fixture.composer")?.value, "/clear ");
  assert.equal(root.querySelector(".n-suggest"), null);
  assert.equal(transport.actions.length, 0);
  app.destroy();
});
