const EDGE_GUARD_PX = 32;
const SLOP = 10;

/** @param {number} x @param {number} width */
export function insideEdges(x, width) {
  return x >= EDGE_GUARD_PX && x <= width - EDGE_GUARD_PX;
}

/** @param {number} extra */
export function rubberBand(extra) {
  return 28 * (1 - 1 / (1 + 0.55 * Math.max(0, extra) / 28));
}

/** @param {boolean} open @param {number} p @param {number} v */
export function releaseOpen(open, p, v) {
  return open ? !(v < -450 || (p < 0.65 && v <= 250)) : v > 450 || (p > 0.35 && v >= -250);
}

/** @param {Element} target @param {HTMLElement} row */
function reserved(target, row) {
  const editable = "input, textarea, [contenteditable]";
  if (target.closest(editable + ", .n-btn[aria-haspopup=menu], .n-split-handle") ||
      document.activeElement?.matches(editable)) return true;
  for (let el = target; el && el !== row; el = /** @type {Element} */ (el.parentElement)) {
    if (el.scrollWidth > el.clientWidth && /auto|scroll/.test(getComputedStyle(el).overflowX)) return true;
  }
  return false;
}

/**
 * @typedef {{ panel: HTMLElement, shade: HTMLElement, open: boolean, width: number,
 * x: number, y: number, last: number, time: number, v: number, base: number,
 * p: number, locked: boolean }} Contact
 * @type {WeakMap<EventTarget, Contact>}
 */
const contacts = new WeakMap();

/** @param {Contact} c @param {number} dx */
function paint(c, dx) {
  const distance = c.base + (c.open ? Math.min(0, dx + SLOP) : Math.max(0, dx - SLOP));
  c.p = Math.max(0, Math.min(1, distance / c.width));
  const extra = matchMedia("(prefers-reduced-motion: reduce)").matches ? 0 : rubberBand(distance - c.width);
  c.panel.classList.add("is-dragging");
  c.shade.classList.add("is-dragging");
  c.panel.style.transform = "translateX(" + ((c.p - 1) * c.width + extra) + "px)";
  c.shade.style.opacity = String(c.p);
}

/** @param {import("./render/index.js").RenderCtx} ctx */
export function drawerHandlers(ctx) {
  const state = ctx.state;
  const blocked = () => state.dropdown || state.contextMenu || state.lightbox || state.drag ||
    document.querySelector(".n-hold-menu, .n-overlay");

  /** @param {TouchEvent} e */
  function finish(e) {
    const row = /** @type {HTMLElement} */ (e.currentTarget);
    const c = contacts.get(row);
    contacts.delete(row);
    if (!c?.locked) return;
    const v = e.timeStamp - c.time > 80 ? 0 : c.v;
    const open = e.type === "touchend" && !blocked() ? releaseOpen(c.open, c.p, v) : c.open;
    for (const el of [c.panel, c.shade]) {
      el.classList.toggle("is-open", open);
      el.classList.remove("is-dragging");
      el.style.removeProperty("transform");
      el.style.removeProperty("opacity");
    }
    if (open === c.open) return;
    if (!open) ctx.closeDrawers();
    else {
      state.drawer = "left";
      ctx.requestRender();
    }
  }

  /** @param {TouchEvent} e */
  function start(e) {
    const row = /** @type {HTMLElement} */ (e.currentTarget);
    finish(e);
    const t = e.touches[0];
    if (e.touches.length !== 1 || !insideEdges(t.clientX, innerWidth) || blocked()) return;
    const target = /** @type {Element} */ (e.target);
    if (reserved(target, row) || state.drawer === "right") return;
    const open = state.drawer !== null;
    const panel = /** @type {HTMLElement|null} */ (row.querySelector(open ? ":scope > .n-drawer-left.is-open" : ":scope > [data-drawer=left]"));
    const shade = /** @type {HTMLElement|null} */ (row.querySelector(":scope > .n-drawer-backdrop"));
    if (!panel || !shade || !panel.offsetWidth || (!open && !ctx.layout.left)) return;
    contacts.set(row, { panel, shade, open, width: panel.offsetWidth, x: t.clientX, y: t.clientY,
      time: e.timeStamp, last: t.clientX, v: 0, p: Number(open), base: 0, locked: false });
  }

  /** @param {TouchEvent} e */
  function move(e) {
    const row = /** @type {HTMLElement} */ (e.currentTarget);
    const c = contacts.get(row);
    if (!c) return;
    if (blocked() || e.touches.length !== 1) return finish(e);
    const t = e.touches[0];
    const dx = t.clientX - c.x;
    const dy = Math.abs(t.clientY - c.y);
    const dt = e.timeStamp - c.time;
    if (dt > 0.5) {
      c.v = dt > 100 ? 0 : c.v + (1 - Math.exp(-dt / 40)) * ((t.clientX - c.last) * 1000 / dt - c.v);
      c.time = e.timeStamp;
      c.last = t.clientX;
    }
    if (!c.locked) {
      const travel = c.open ? -dx : dx;
      if (travel < SLOP || travel <= dy * 1.5) {
        if (dy >= SLOP || travel <= -SLOP) contacts.delete(row);
        return;
      }
      c.locked = true;
      c.base = c.panel.getBoundingClientRect().right;
    }
    if (e.cancelable) e.preventDefault();
    paint(c, dx);
  }
  return { touchstart: start, touchmove: move, touchend: finish, touchcancel: finish };
}
