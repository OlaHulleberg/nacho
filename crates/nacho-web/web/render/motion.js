/**
 * @typedef {import("../types.js").UiNode} UiNode
 * @typedef {import("../types.js").UiActionReq} UiActionReq
 * @typedef {import("../types.js").SubmitPreview} SubmitPreview
 */

/**
 * @param {UiNode} node
 * @param {string} id
 * @param {string} text
 * @returns {boolean}
 */
function bindText(node, id, text) {
  if (node.type === "selectable_text" && node.id === id) {
    node.value = text;
    return true;
  }
  if (node.type === "split_pane") return bindText(node.first, id, text) || bindText(node.second, id, text);
  return "children" in node && Boolean(node.children?.some((child) => bindText(child, id, text)));
}

/**
 * @param {SubmitPreview} spec
 * @param {UiActionReq} request
 * @returns {UiNode | null}
 */
export function previewNode(spec, request) {
  if (request.service !== spec.service || request.action_id !== spec.action_id) return null;
  const payload = /** @type {{fields?: Record<string, unknown>, text?: unknown} | null} */ (request.payload);
  const field = payload?.fields?.[spec.field_id] ?? (request.surface_id === spec.field_id ? payload?.text : null);
  const text = typeof field === "string" ? field.trim() : "";
  if (!text || (spec.skip_prefix && text.startsWith(spec.skip_prefix))) return null;
  const node = structuredClone(spec.replacement);
  return bindText(node, spec.text_id, text) ? node : null;
}

/**
 * @param {Element} container
 * @param {string | undefined} action
 * @param {Window} win
 */
export function capturePositions(container, action, win) {
  if (win.matchMedia("(prefers-reduced-motion: reduce)").matches) return null;
  const before = Array.from(container.querySelectorAll("[data-layout-duration]"))
    .filter((el) => !el.hasAttribute("data-layout-action") || el.getAttribute("data-layout-action") === action)
    .map((el) => ({ el, rect: el.getBoundingClientRect() }));
  return () => {
    for (const { el, rect } of before) {
      if (!container.contains(el) || !el.animate) continue;
      const duration = Number(el.getAttribute("data-layout-duration"));
      const next = el.getBoundingClientRect();
      const x = rect.left - next.left;
      const y = rect.top - next.top;
      if (duration > 0 && (x || y)) {
        el.animate([{ translate: `${x}px ${y}px` }, { translate: "0 0" }], { duration, easing: "cubic-bezier(.3,.42,.26,1)" });
      }
    }
  };
}
