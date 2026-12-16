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
  const fill = parseHexColor(shape.fill);
  const stroke = parseHexColor(shape.stroke);
  if (shape.kind === "text") return { fill: fill ?? tone ?? "currentColor", stroke: "none", width: "0" };
  const outline = shape.kind === "line" || !fill ? "currentColor" : "none";
  return {
    fill: shape.kind === "line" ? "none" : fill ?? "none",
    stroke: stroke ?? tone ?? outline,
    width: String(Math.max(0, Math.min(32, num(shape.stroke_width ?? 1.5)))),
  };
}

/**
 * Black or white, whichever reads better on a #RRGGBB fill (WCAG relative luminance).
 * @param {string} hex
 * @returns {string}
 */
export function inkOn(hex) {
  const lin = (/** @type {number} */ i) => {
    const c = parseInt(hex.slice(i, i + 2), 16) / 255;
    return c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  };
  const l = 0.2126 * lin(1) + 0.7152 * lin(3) + 0.0722 * lin(5);
  return (l + 0.05) / 0.05 > 1.05 / (l + 0.05) ? "#000000" : "#FFFFFF";
}

/** @param {any} shape @param {{ fill: string }} p @param {number} x @param {number} y */
function label(shape, p, x, y) {
  if (!shape.label) return null;
  const fg = p.fill === "none" ? "currentColor" : inkOn(p.fill);
  return s("text", { x: String(x), y: String(y), "text-anchor": "middle", "dominant-baseline": "middle", "font-size": "12", fill: fg, "pointer-events": "none" }, String(shape.label));
}

/** @param {any} shape @param {string} marker @returns {VElement | null} */
function drawShape(shape, marker) {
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
      return s("line", { ...common, x1: String(num(shape.x1)), y1: String(num(shape.y1)), x2: String(num(shape.x2)), y2: String(num(shape.y2)), "marker-end": shape.arrow ? `url(#${marker})` : undefined });
    case "text":
      return s("text", { x: String(num(shape.x)), y: String(num(shape.y)), fill: p.fill, "font-size": String(Math.max(6, Math.min(96, num(shape.size ?? 13)))) }, String(shape.value ?? ""));
    default:
      return null;
  }
}

/** @param {unknown} id @returns {string} */
function markerId(id) {
  return `n-canvas-arrow-${String(id ?? "").replace(/[^A-Za-z0-9_-]/g, "_")}`;
}

/** @param {any} node @param {RenderCtx} ctx @param {any} shape @returns {(() => void) | undefined} */
function activation(node, ctx, shape) {
  const target = node.on_click;
  if (!target?.action_id || typeof shape.id !== "string" || !shape.id) return undefined;
  const base = target.payload && typeof target.payload === "object" && !Array.isArray(target.payload) ? target.payload : {};
  return () =>
    void ctx.dispatch({ surface_id: node.id, plugin_id: target.plugin_id ?? "", service: target.service ?? "", action_id: target.action_id, payload: { ...base, shape_id: shape.id } });
}

/** @param {() => void} activate @returns {Record<string, (event: any) => void>} */
function hitHandlers(activate) {
  return {
    click: (/** @type {MouseEvent} */ event) => {
      event.stopPropagation();
      activate();
    },
    keydown: (/** @type {KeyboardEvent} */ event) => {
      if (event.target !== event.currentTarget || (event.key !== "Enter" && event.key !== " ")) return;
      event.preventDefault();
      event.stopPropagation();
      activate();
    },
  };
}

/** @param {string} id @returns {VElement} */
function arrowDefs(id) {
  return s("defs", null, [
    s("marker", { id, viewBox: "0 0 10 10", refX: "9", refY: "5", markerWidth: "7", markerHeight: "7", orient: "auto-start-reverse" }, [
      s("path", { d: "M0,0 L10,5 L0,10 z", fill: "context-stroke" }),
    ]),
  ]);
}

/**
 * A vector drawing from data: rects, circles, lines (optionally arrows) and text in a fixed
 * coordinate space that scales to the panel width. Colours are #RRGGBB or a theme tone only;
 * nothing is fetched. Shapes with an id are clickable when the node has an on_click target.
 * @param {any} node
 * @param {RenderCtx} ctx
 * @returns {VElement}
 */
export function renderCanvas(node, ctx) {
  const w = Math.max(1, Math.min(MAX_SIDE, num(node.width)));
  const h = Math.max(1, Math.min(MAX_SIDE, num(node.height)));
  const shapes = Array.isArray(node.shapes) ? node.shapes.slice(0, MAX_SHAPES) : [];
  const bg = parseHexColor(node.background);
  const marker = markerId(node.id);
  const defs = shapes.some((/** @type {any} */ shape) => shape?.kind === "line" && shape.arrow) ? arrowDefs(marker) : null;
  const drawn = shapes.map((/** @type {any} */ shape) => {
    const el = drawShape(shape, marker);
    const activate = el ? activation(node, ctx, shape) : undefined;
    if (!el || !activate) return el;
    const name = String(shape.label ?? shape.id);
    return s("g", { class: "n-canvas-hit", role: "button", tabindex: "0", "aria-label": name, "data-shape": shape.id, on: hitHandlers(activate) }, [s("title", null, name), el]);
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
