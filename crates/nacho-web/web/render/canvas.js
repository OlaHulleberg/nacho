import { s } from "./h.js";
import { parseHexColor, toneFg } from "../theme.js";

/**
 * @typedef {import("./h.js").VElement} VElement
 * @typedef {import("./index.js").RenderCtx} RenderCtx
 */

const MAX_SIDE = 4096;
const MAX_SHAPES = 2000;

/** @param {unknown} v @returns {number} */
function num(v) {
  const n = typeof v === "number" ? v : Number(v);
  return Number.isFinite(n) ? Math.max(-MAX_SIDE * 2, Math.min(MAX_SIDE * 2, n)) : 0;
}

/** @param {any} shape @returns {{ fill: string, stroke: string, width: string }} */
function paint(shape) {
  const tone = shape.tone ? toneFg(shape.tone) : null;
  return {
    fill: parseHexColor(shape.fill) ?? (shape.kind === "text" ? tone ?? "currentColor" : "none"),
    stroke: parseHexColor(shape.stroke) ?? (shape.kind === "text" ? "none" : tone ?? "currentColor"),
    width: String(Math.max(0, Math.min(32, num(shape.stroke_width ?? 1.5)))),
  };
}

/** @param {any} shape @param {{ fill: string }} p @param {number} x @param {number} y */
function label(shape, p, x, y) {
  if (!shape.label) return null;
  const fg = p.fill === "none" ? "currentColor" : "#FFFFFF";
  return s("text", { x: String(x), y: String(y), "text-anchor": "middle", "dominant-baseline": "middle", "font-size": "12", fill: fg, "pointer-events": "none" }, String(shape.label));
}

/** @param {any} shape @returns {VElement | null} */
function drawShape(shape) {
  const p = paint(shape);
  const common = { fill: p.fill, stroke: p.stroke, "stroke-width": p.width };
  switch (shape.kind) {
    case "rect": {
      const [x, y, w, h] = [num(shape.x), num(shape.y), Math.max(0, num(shape.w)), Math.max(0, num(shape.h))];
      const r = String(Math.max(0, num(shape.radius)));
      return s("g", null, [s("rect", { ...common, x: String(x), y: String(y), width: String(w), height: String(h), rx: r, ry: r }), label(shape, p, x + w / 2, y + h / 2)]);
    }
    case "circle": {
      const [cx, cy, r] = [num(shape.cx), num(shape.cy), Math.max(0, num(shape.r))];
      return s("g", null, [s("circle", { ...common, cx: String(cx), cy: String(cy), r: String(r) }), label(shape, p, cx, cy)]);
    }
    case "line":
      return s("line", { ...common, x1: String(num(shape.x1)), y1: String(num(shape.y1)), x2: String(num(shape.x2)), y2: String(num(shape.y2)), "marker-end": shape.arrow ? "url(#n-canvas-arrow)" : undefined });
    case "text":
      return s("text", { x: String(num(shape.x)), y: String(num(shape.y)), fill: p.fill, "font-size": String(Math.max(6, Math.min(96, num(shape.size ?? 13)))) }, String(shape.value ?? ""));
    default:
      return null;
  }
}

/** @param {any} node @param {RenderCtx} ctx @param {any} shape */
function clickHandler(node, ctx, shape) {
  if (!node.action_id || typeof shape.id !== "string" || !shape.id) return undefined;
  return () => void ctx.dispatch({ surface_id: node.id, plugin_id: node.plugin_id ?? "", service: node.service ?? "", action_id: node.action_id, payload: { shape_id: shape.id } });
}

/**
 * A vector drawing from data: rects, circles, lines (optionally arrows) and text in a fixed
 * coordinate space that scales to the panel width. Colours are #RRGGBB or a theme tone only;
 * nothing is fetched. Shapes with an id are clickable when the node names an action.
 * @param {any} node
 * @param {RenderCtx} ctx
 * @returns {VElement}
 */
export function renderCanvas(node, ctx) {
  const w = Math.max(1, Math.min(MAX_SIDE, num(node.width)));
  const h = Math.max(1, Math.min(MAX_SIDE, num(node.height)));
  const shapes = Array.isArray(node.shapes) ? node.shapes.slice(0, MAX_SHAPES) : [];
  const bg = parseHexColor(node.background);
  const defs = s("defs", null, [
    s("marker", { id: "n-canvas-arrow", viewBox: "0 0 10 10", refX: "9", refY: "5", markerWidth: "7", markerHeight: "7", orient: "auto-start-reverse" }, [
      s("path", { d: "M0,0 L10,5 L0,10 z", fill: "currentColor" }),
    ]),
  ]);
  const drawn = shapes.map((shape) => {
    const el = drawShape(shape);
    const click = el ? clickHandler(node, ctx, shape) : undefined;
    if (!el || !click) return el;
    return s("g", { class: "n-canvas-hit", role: "button", tabindex: "0", "data-shape": shape.id, on: { click } }, [s("title", null, String(shape.label ?? shape.id)), el]);
  });
  return s(
    "svg",
    {
      key: `canvas:${node.id}`,
      class: "n-canvas",
      viewBox: `0 0 ${w} ${h}`,
      role: "img",
      "aria-label": node.alt ?? "Drawing",
      preserveAspectRatio: "xMidYMid meet",
      style: { width: "100%", "max-width": `${w}px`, "aspect-ratio": `${w} / ${h}`, display: "block" },
    },
    [defs, bg ? s("rect", { x: "0", y: "0", width: String(w), height: String(h), fill: bg }) : null, ...drawn],
  );
}
