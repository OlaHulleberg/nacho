import { h } from "./h.js";
import { patchChildren } from "./index.js";
import { icon } from "../icons.js";
import { toneFg } from "../theme.js";

/** @typedef {import("../types.js").DropdownItem} Item */
/** @type {(() => void) | undefined} */
let dismiss;

/**
 * @param {HTMLElement} button
 * @param {Item[]} items
 * @param {(item: Item) => void} choose
 */
export function openHoldMenu(button, items, choose) {
  dismiss?.();
  const controller = new AbortController();
  const { signal } = controller;
  const menu = document.createElement("div");
  menu.className = "n-hold-menu";
  menu.role = "menu";
  patchChildren(menu, items.map((item, index) => h("button", {
    type: "button", role: "menuitem", disabled: item.disabled,
    class: item.divider === "before" ? "is-separated" : "",
    style: { "--delay": Math.min(6, items.length - index - 1) * 16 + "ms", color: toneFg(item.tone) },
    on: { click: () => commit(index) },
  }, [
    item.icon ? icon(item.icon, 17) : null,
    h("span", {}, [item.label, item.subtitle && h("small", {}, item.subtitle)]),
    item.active ? icon("check", 15) : null,
  ])));
  document.body.append(menu);
  button.setAttribute("aria-expanded", "true");
  const bounds = button.getBoundingClientRect();
  menu.style.left = Math.max(8, bounds.right - menu.offsetWidth) + "px";
  menu.style.top = Math.max(8, bounds.top - menu.offsetHeight - 8) + "px";
  const rows = [...menu.querySelectorAll("button")];
  let selected = -1;
  function close() {
    if (signal.aborted) return;
    controller.abort();
    dismiss = undefined;
    button.removeAttribute("aria-expanded");
    menu.inert = true;
    menu.classList.add("is-leaving");
    if (window.matchMedia("(prefers-reduced-motion: reduce)").matches) menu.remove();
    else setTimeout(() => menu.remove(), 120);
  }
  dismiss = close;
  /** @param {number} index */
  function commit(index) {
    if (signal.aborted || !button.isConnected || !items[index] || items[index].disabled) return;
    close();
    choose(items[index]);
  }
  /** @param {number} index */
  function highlight(index) {
    rows[selected]?.classList.remove("is-hot");
    selected = rows[index]?.disabled ? -1 : index;
    rows[selected]?.classList.add("is-hot");
  }
  /** @param {PointerEvent} e */
  function move(e) {
    const hit = document.elementFromPoint(e.clientX, e.clientY);
    highlight(rows.findIndex(row => row.contains(hit)));
  }
  /** @param {PointerEvent} e */
  function release(e) {
    move(e);
    if (selected >= 0) commit(selected);
    else if (!button.contains(document.elementFromPoint(e.clientX, e.clientY))) close();
  }
  menu.addEventListener("pointermove", move);
  menu.addEventListener("pointerleave", () => highlight(-1));
  menu.addEventListener("mousedown", e => e.preventDefault());
  window.addEventListener("pointerdown", e => {
    if (menu.contains(/** @type {Node} */ (e.target))) return;
    close();
  }, { signal });
  window.addEventListener("keydown", e => {
    if (!["Escape", "ArrowUp", "ArrowDown", "Enter"].includes(e.key)) return;
    e.stopImmediatePropagation();
    e.preventDefault();
    if (e.key === "Escape") return close();
    if (e.key === "Enter") return commit(selected);
    const step = e.key === "ArrowUp" ? -1 : 1;
    let i = selected < 0 && step < 0 ? 0 : selected;
    for (let n = 0; n < rows.length; n++) {
      i = (i + step + rows.length) % rows.length;
      if (!rows[i].disabled) return highlight(i);
    }
  }, { capture: true, signal });
  window.addEventListener("blur", close, { signal });
  window.addEventListener("resize", close, { signal });
  const observer = new MutationObserver(() => {
    if (!button.isConnected || button.getAttribute("aria-disabled") === "true") close();
  });
  observer.observe(document.body, { childList: true, subtree: true, attributes: true, attributeFilter: ["aria-disabled"] });
  signal.addEventListener("abort", () => observer.disconnect());
  return { move, release, close };
}
