import { test } from "node:test";
import assert from "node:assert/strict";

import { boot } from "../app.js";
import { FakeEvent, installFakeDom } from "./fake-dom.js";
import { fakeTransport, tick } from "./harness.js";

const button = (id) => ({ type: "action_button", id, label: id, action_id: "fallback", disabled: id === "next" });
const rows = (options) => options.map(({ id }) => ({
  type: "clickable", id, action_id: "fallback", children: [{ type: "icon", name: "circle" }, { type: "text", value: id }],
}));
const options = ["red", "green", "blue"].map((value) => ({ id: value, value, selected: false }));
const counter = { type: "box", style: { key: "count" }, children: [{ type: "rich_text", value: "0 selected" }] };
const target = { plugin_id: "sample", service: "sample", action_id: "send", payload: { id: 42 } };

function fixture() {
  const choice = { type: "choice", multiple: false, min: 1, max: 1, options };
  const input = { type: "text_input", field_id: "note", submit_action: "fallback" };
  const pages = [
    { id: "one", input: choice },
    { id: "many", input: { ...choice, multiple: true, count_key: "count", min: 2, max: 2 },
      children: [counter, ...rows(options), button("back"), button("next")] },
    { id: "last", input: { type: "text", required: true, value: "", field_id: "note", max_length: 3 },
      children: [input, button("back"), { ...button("next"), field_ids: ["note"] }] },
  ];
  const local_form = { next_id: "next", back_id: "back", initial: 0, submit: target, pages };
  const exit = { kind: "slide_down", on: [target], collapse: true, duration_ms: 140 };
  return { root: { type: "box", style: { key: "card", local_form, exit }, children: [...rows(options), button("next")] } };
}

test("local form navigation needs no transport and rejected submission restores the draft", async (t) => {
  const { win, doc } = installFakeDom();
  const snapshot = fixture();
  const transport = fakeTransport(snapshot);
  const reply = Promise.withResolvers();
  transport.dispatchAction = (req) => {
    transport.actions.push(req);
    return reply.promise;
  };
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const app = boot(transport, { root, window: win });
  t.after(() => app.destroy());
  await tick();
  const frame = () => win.flushFrames();
  frame();
  const click = (el) => { el.click(); frame(); };
  const next = () => root.querySelector('[data-surface-id="next"]');
  const choices = () => root.querySelectorAll(".n-click");
  assert.ok(next().hasAttribute("disabled"));
  click(choices()[1]);
  assert.equal(choices()[1].getAttribute("aria-pressed"), "true");
  assert.equal(next().hasAttribute("disabled"), false);
  click(choices()[2]);
  assert.equal(choices()[1].getAttribute("aria-pressed"), null);
  click(next());
  click(choices()[2]);
  assert.ok(next().hasAttribute("disabled"));
  click(choices()[0]);
  assert.equal(choices().length, 2);
  assert.match(root.textContent, /2 selected/);
  click(choices()[0]);
  assert.equal(choices().length, 3);
  click(choices()[1]);
  click(root.querySelector('[data-surface-id="back"]'));
  assert.equal(choices()[2].getAttribute("aria-pressed"), "true");
  click(next());
  assert.match(root.textContent, /2 selected/);
  click(next());
  const note = root.querySelector("input");
  const enter = (value) => {
    note.value = value;
    note.dispatchEvent(new FakeEvent("input", { bubbles: true }));
    note.dispatchEvent(new FakeEvent("keydown", { key: "Enter", bubbles: true }));
  };
  enter(" ");
  frame();
  assert.equal(note.getAttribute("aria-invalid"), "true");
  enter("long");
  frame();
  assert.equal(note.getAttribute("aria-invalid"), "true");
  assert.equal(transport.actions.length, 0);
  assert.equal(transport.fetches, 1);
  enter(" a😀b ");
  enter(" a😀b ");
  frame();
  assert.equal(root.querySelector("[data-exit-spec]").style.display, "none");
  assert.deepEqual(transport.actions, [{
    ...target, surface_id: "next", payload: { id: 42, answers: [
      { step_id: "one", selected: ["blue"] }, { step_id: "many", selected: ["green", "blue"] },
      { step_id: "last", text: "a😀b" },
    ] },
  }]);
  reply.resolve({ ok: false, message: "Try again" });
  await tick();
  frame();
  assert.notEqual(root.querySelector("[data-exit-spec]").style.display, "none");
  assert.equal(root.querySelector("input").value, " a😀b ");
  click(next());
  assert.equal(transport.actions.length, 2);
  assert.deepEqual(transport.actions[1], transport.actions[0]);
});

test("an Other choice accepts a custom answer without intermediate requests", async (t) => {
  const { win, doc } = installFakeDom();
  const snapshot = fixture();
  const form = snapshot.root.style.local_form;
  form.pages.length = 1;
  const text_input = { type: "text_input", field_id: "custom", submit_action: "fallback" };
  form.pages[0].input.options = [...options, { id: "other", value: "", selected: false, text_input }];
  snapshot.root.children = [...rows(form.pages[0].input.options), button("next")];
  const transport = fakeTransport(snapshot);
  const root = doc.createElement("div");
  doc.body.appendChild(root);
  const app = boot(transport, { root, window: win });
  t.after(() => app.destroy());
  await tick();
  win.flushFrames();
  const click = (el) => { el.click(); win.flushFrames(); };
  const choose = (i) => click(root.querySelectorAll(".n-click")[i]);
  const next = () => click(root.querySelector('[data-surface-id="next"]'));
  choose(3);
  next();
  assert.equal(root.querySelector("input").getAttribute("aria-invalid"), "true");
  choose(1);
  assert.equal(root.querySelector("input"), null);
  choose(3);
  const field = root.querySelector("input");
  field.value = "  Indigo  ";
  field.dispatchEvent(new FakeEvent("input", { bubbles: true }));
  assert.equal(transport.actions.length, 0);
  next();
  assert.equal(transport.actions.length, 1);
  assert.deepEqual(transport.actions[0].payload.answers, [{ step_id: "one", text: "Indigo" }]);
});
