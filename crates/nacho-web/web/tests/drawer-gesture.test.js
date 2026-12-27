import { test } from "node:test";
import assert from "node:assert/strict";
import { drawerHandlers, insideEdges, releaseOpen, rubberBand } from "../drawer-gesture.js";

test("both edges are reserved", () => {
  assert.deepEqual([12, 32, 80, 380, 400].map(x => insideEdges(x, 412)), [false, true, true, true, false]);
});

test("elastic pull has a bounded continuous response", () => {
  assert.equal(rubberBand(-1), 0);
  assert.ok(Math.abs(rubberBand(.001) / .001 - .55) < .001);
  assert.ok(rubberBand(10000) < 28);
});

test("flicks override travel, reversals veto distance", () => {
  for (const [p,v,open] of [[.1,451,true],[.35,0,false],[.36,0,true],[.6,-251,false]]) {
    assert.equal(releaseOpen(false,p,v), open);
    assert.equal(releaseOpen(true,1-p,-v), !open);
  }
});

function fixture(t, open = false) {
  const state = { drawer: open ? "left" : null };
  const ctx = { state, layout: { left: true }, requestRender() {}, closeDrawers() { state.drawer = null; } };
  const handlers = drawerHandlers(ctx);
  const el = () => ({
    style: { removeProperty(name) { delete this[name]; } },
    classList: { add() {}, remove() {}, toggle() {} },
  });
  const panel = { ...el(), offsetWidth: 240, getBoundingClientRect: () => ({ right: open ? 240 : 0 }) };
  const shade = el();
  const row = { querySelector: selector => selector.includes("backdrop") ? shade : panel };
  const target = { closest: () => null, parentElement: row };
  const globals = { innerWidth: 412, document: { querySelector: () => null },
    getComputedStyle: () => ({ overflowX: "auto" }), matchMedia: () => ({ matches: false }) };
  Object.assign(globalThis, globals);
  t.after(() => { for (const key of Object.keys(globals)) delete globalThis[key]; });
  function touch(type, clientX, timeStamp, clientY = 200) {
    let prevented = false;
    handlers[type]({ type, timeStamp, target, currentTarget: row, touches: [{ clientX, clientY }],
      cancelable: true, preventDefault() { prevented = true; } });
    return prevented;
  }
  return { touch, target, panel, shade, state };
}

test("touch tracks after slop, cancel never commits", t => {
  const { touch, panel, shade, state } = fixture(t);
  assert.equal(touch("touchstart", 80, 0), false);
  assert.equal(touch("touchmove", 90, 10), true);
  assert.equal(panel.style.transform, "translateX(-240px)");
  touch("touchmove", 210, 50);
  assert.equal(panel.style.transform, "translateX(-120px)");
  assert.equal(shade.style.opacity, "0.5");
  touch("touchcancel", 210, 60);
  assert.equal(state.drawer, null);
  assert.equal(panel.style.transform, undefined);
});

test("scrim flick closes and a paused short drag stays open", t => {
  const { touch, state } = fixture(t, true);
  for (const [start, delay, expected] of [[0, 150, "left"], [300, 10, null]]) {
    touch("touchstart", 330, start);
    touch("touchmove", 278, start + 40);
    touch("touchend", 278, start + 40 + delay);
    assert.equal(state.drawer, expected);
  }
});

test("scroll, input, hold and OS gesture zones keep control", t => {
  const { touch, target, state } = fixture(t);
  for (const x of [12, 400, 80]) {
    touch("touchstart", x, 0);
    assert.equal(touch("touchmove", x + 4, 10, 216), false);
    assert.equal(touch("touchmove", x + 180, 50), false);
  }
  for (const props of [{ scrollWidth: 800, clientWidth: 300 }, { scrollWidth: 0, closest: () => target }]) {
    Object.assign(target, props);
    touch("touchstart", 80, 0);
    assert.equal(touch("touchmove", 260, 30), false);
  }
  target.closest = () => null;
  touch("touchstart", 80, 0);
  document.querySelector = () => target;
  assert.equal(touch("touchmove", 260, 30), false);
  touch("touchend", 260, 40);
  assert.equal(state.drawer, null);
});
