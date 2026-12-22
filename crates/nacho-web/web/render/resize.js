import { h, px } from "./h.js";

/** @type {WeakMap<HTMLElement, { id: number, x: number, width: number }>} */
const drags = new WeakMap();

/**
 * @param {import("./index.js").RenderCtx} ctx
 * @param {import("./h.js").VElement} box
 * @param {string} key
 * @param {number} saved
 * @param {import("../types.js").WidthResize} spec
 */
export function resizableBox(ctx, box, key, saved, spec) {
  const { pendingWidths } = ctx.state;
  const min = spec.min_px;
  const max = Math.max(min, Math.min(spec.max_px, ctx.viewport.width - spec.min_remaining_px));
  /** @param {number} value */
  const clamp = (value) => Math.round(Math.max(min, Math.min(max, value)));
  const width = clamp(pendingWidths.get(key) ?? saved);

  /** @param {HTMLElement} grip @param {number} value */
  function preview(grip, value) {
    grip.parentElement?.style.setProperty("width", `${value}px`);
    grip.setAttribute("aria-valuenow", String(value));
  }

  /** @param {HTMLElement} grip @param {number} value */
  function commit(grip, value) {
    preview(grip, clamp(value));
    if (value === width) return;
    pendingWidths.set(key, value);
    const target = spec.on_resize;
    const payload = { .../** @type {object} */ (target.payload), width: value };
    void ctx.dispatch({ ...target, plugin_id: target.plugin_id ?? "", surface_id: key, payload }).finally(() => {
      if (pendingWidths.get(key) === value) pendingWidths.delete(key);
      ctx.requestRender();
    });
  }

  /** @param {PointerEvent} event */
  function end(event) {
    const grip = /** @type {HTMLElement} */ (event.currentTarget);
    const drag = drags.get(grip);
    if (!drag || drag.id !== event.pointerId) return;
    drags.delete(grip);
    grip.removeAttribute("data-dragging");
    if (event.type === "pointerup") commit(grip, clamp(drag.width + event.clientX - drag.x));
    else preview(grip, width);
  }

  const grip = h("div", {
    class: "n-width-grip",
    role: "separator", tabindex: "0", "aria-label": "Resize panel", "aria-orientation": "vertical",
    "aria-valuemin": min, "aria-valuemax": max, "aria-valuenow": width,
    title: "Drag to resize · Double-click to reset",
    on: {
      pointerdown: (/** @type {PointerEvent} */ event) => {
        if (event.button !== 0 || !event.isPrimary) return;
        event.preventDefault();
        event.stopPropagation();
        const grip = /** @type {HTMLElement} */ (event.currentTarget);
        grip.setPointerCapture(event.pointerId);
        grip.setAttribute("data-dragging", "");
        drags.set(grip, { id: event.pointerId, x: event.clientX, width });
      },
      pointermove: (/** @type {PointerEvent} */ event) => {
        const grip = /** @type {HTMLElement} */ (event.currentTarget);
        const drag = drags.get(grip);
        if (drag?.id === event.pointerId) preview(grip, clamp(drag.width + event.clientX - drag.x));
      },
      pointerup: end,
      pointercancel: end,
      lostpointercapture: end,
      dblclick: (event) => commit(event.currentTarget, spec.default_px),
      keydown: (/** @type {KeyboardEvent} */ event) => {
        const step = event.shiftKey ? 1 : 8;
        const values = new Map([
          ["ArrowLeft", clamp(width - step)], ["ArrowRight", clamp(width + step)],
          ["Home", min], ["End", max], ["Enter", spec.default_px],
        ]);
        const next = values.get(event.key);
        if (next === undefined) return;
        event.preventDefault();
        commit(/** @type {HTMLElement} */ (event.currentTarget), next);
      },
    },
  });
  box.style.width = "100%";
  return h("div", { class: "n-resizable", style: { width: px(width), height: box.style.height } }, [box, grip]);
}
