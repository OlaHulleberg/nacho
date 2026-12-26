/**
 * @typedef {{row: HTMLElement, rect: DOMRect}} Row
 * @typedef {{id: string, duration: number, rows: Row[]}} Fold
 */

const MAX_ROWS = 4;
const MAX_TRAVEL = 96;

/** @param {number} t */
function smooth(t) {
  const x = Math.min(1, Math.max(0, t));
  return x * x * (3 - 2 * x);
}

/** @param {HTMLElement} target @param {DOMRect} box @param {Row[]} rows */
function tuckRows(target, box, rows) {
  const first = rows[0].rect;
  const height = rows[rows.length - 1].rect.bottom - first.top;
  const shift = first.top - box.top;
  const column = target.closest(".n-scroll")?.firstElementChild;
  const anchor = column instanceof HTMLElement && column.contains(target) && shift < -1 ? column : null;
  if (rows.length > MAX_ROWS || height > box.height + MAX_TRAVEL || Math.abs(first.width - box.width) > 20 ||
      Math.abs(shift) > (anchor ? MAX_TRAVEL : 2) || rows.some(({ row }) => row.isConnected)) return null;

  const layer = target.ownerDocument.createElement("div");
  layer.className = "n-fold-rows";
  layer.inert = true;
  layer.setAttribute("aria-hidden", "true");
  for (const { row, rect } of rows) {
    row.removeAttribute("data-handoff-to");
    row.style.top = `${rect.top - first.top}px`;
    layer.appendChild(row);
  }
  target.appendChild(layer);
  return { layer, space: Math.max(0, height - box.height), anchor, shift };
}

/** @param {HTMLElement} target @param {Fold} fold @param {Window} win @param {MediaQueryList} preference */
function playFold(target, { id, rows, duration }, win, preference) {
  const box = target.getBoundingClientRect();
  const clip = target.closest(".n-scroll")?.getBoundingClientRect();
  if (!box.width || !box.height || box.top < Math.max(0, clip?.top ?? 0) ||
      box.bottom > Math.min(win.innerHeight, clip?.bottom ?? Infinity)) return;

  const tucked = tuckRows(target, box, rows);
  target.setAttribute("data-folding", "");
  const start = performance.now();
  /** @param {number} now */
  const frame = (now) => {
    const t = Math.max(0, (now - start) / duration);
    if (t >= 1 || preference.matches || !target.isConnected || target.getAttribute("data-label-id") !== id) {
      tucked?.layer.remove();
      tucked?.anchor?.style.removeProperty("translate");
      target.removeAttribute("data-folding");
      for (const prop of ["space", "in", "out", "turn"]) target.style.removeProperty("--fold-" + prop);
      return;
    }
    const remaining = (1 - t) ** 3 * (1 + 3 * t);
    const reveal = smooth((t - (tucked ? 0.16 : 0)) / 0.55);
    tucked?.anchor?.style.setProperty("translate", `0 ${tucked.shift * remaining}px`);
    target.style.setProperty("--fold-space", `${(tucked?.space ?? 0) * remaining}px`);
    target.style.setProperty("--fold-in", String(reveal));
    target.style.setProperty("--fold-out", String(1 - smooth(t / 0.32)));
    target.style.setProperty("--fold-turn", String(1 - smooth((t - 0.21) / 0.79)));
    win.requestAnimationFrame(frame);
  };
  frame(start);
}

/** @param {Element} container @param {Window} win @param {MediaQueryList} preference */
export function captureLabels(container, win, preference) {
  /** @type {Map<string, Fold>} */
  const folds = new Map();
  for (const row of container.querySelectorAll("[data-handoff-to]")) {
    const id = row.getAttribute("data-handoff-to");
    const duration = Number(row.getAttribute("data-handoff-ms"));
    if (!id || !(duration > 0) || !(row instanceof HTMLElement)) continue;
    const fold = folds.get(id) ?? { id, duration, rows: [] };
    if (fold.rows.length <= MAX_ROWS) fold.rows.push({ row, rect: row.getBoundingClientRect() });
    folds.set(id, fold);
  }
  return () => {
    if (!folds.size || preference.matches) return;
    for (const row of container.querySelectorAll("[data-handoff-to]")) folds.delete(row.getAttribute("data-handoff-to") ?? "");
    if (!folds.size) return;
    for (const target of container.querySelectorAll("[data-label-id]")) {
      const fold = folds.get(target.getAttribute("data-label-id") ?? "");
      if (fold && target instanceof HTMLElement) playFold(target, fold, win, preference);
    }
  };
}
