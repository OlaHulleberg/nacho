import { cx, h } from "./h.js";
import { icon } from "../icons.js";
import { DRAWER_BREAKPOINT, swipeHandlers } from "../mobile.js";

/**
 * @typedef {import("./h.js").VElement} VElement
 * @typedef {import("./index.js").RenderCtx} RenderCtx
 * @typedef {import("../types.js").DropdownNode} DropdownNode
 * @typedef {import("../types.js").DropdownItem} DropdownItem
 * @typedef {import("./dropdown.js").DropdownModel} DropdownModel
 */

/** @param {DropdownNode} node @param {RenderCtx} ctx */
export function isPickerSheet(node, ctx) {
  const { width, height, coarse } = ctx.viewport;
  const phone = width < DRAWER_BREAKPOINT || (coarse && height < 500 && width < 960);
  return phone && Boolean(node.items?.some((item) => item.pin));
}

/**
 * @param {DropdownItem} item
 * @param {() => void} select
 * @param {VElement | null} [pin]
 * @param {boolean} [highlight]
 */
export function pickerItem(item, select, pin = null, highlight = false) {
  const meta = [item.subtitle, item.badge, item.pin?.pinned && (item.subgroup || item.group)]
    .filter(Boolean).join(" · ");
  return h("div", {
    key: item.id,
    class: cx("n-menu-item", item.active && "is-active", highlight && "is-highlight", item.tone === "danger" && "is-danger"),
  }, [
    h("button", {
      type: "button", class: "n-picker-choice", disabled: item.disabled,
      "aria-pressed": String(Boolean(item.active)),
      on: { click: item.disabled ? undefined : select },
    }, [
      item.icon ? icon(item.icon, 18, { class: "n-menu-icon" }) : null,
      h("span", { class: "n-menu-text" }, [
        h("span", { class: "n-menu-label" }, item.label),
        meta ? h("span", { class: "n-menu-sub" }, meta) : null,
      ]),
      item.active ? icon("check", 18, { class: "n-menu-check" }) : null,
    ]),
    pin,
  ]);
}

/** @param {RenderCtx} ctx */
function resetResults(ctx) {
  const open = ctx.state.dropdown;
  if (!open) return;
  open.highlight = 0;
  open.reveal = true;
  open.preview = false;
  open.limit = undefined;
  ctx.requestRender();
}

/** @param {DropdownNode} node @param {DropdownModel} model @param {RenderCtx} ctx */
function filters(node, model, ctx) {
  const choose = (/** @type {string | null} */ group) => {
    ctx.state.dropdownGroups.set(node.id, group);
    resetResults(ctx);
  };
  const groups = [{ name: null, icon: "layout-grid" }, ...model.groups];
  return h("div", { class: "n-picker-filters n-scrollbar" }, groups.map(({ name, icon: glyph }) => {
    const active = model.selectedGroup === name;
    return h("button", {
      key: name ?? "", type: "button", "aria-pressed": String(active),
      hooks: { create: (el) => { if (active) el.scrollIntoView({ inline: "nearest", block: "nearest" }); } },
      on: { click: (event) => {
        event.currentTarget.scrollIntoView({ inline: "nearest", block: "nearest" });
        choose(name);
      } },
    }, [glyph ? icon(glyph, 16) : null, name ?? "All"]);
  }));
}

/** @param {DropdownModel} model @param {RenderCtx} ctx */
function search(model, ctx) {
  const open = ctx.state.dropdown;
  if (!open) return null;
  const update = (/** @type {string} */ query) => {
    open.query = query;
    resetResults(ctx);
  };
  return h("div", { class: "n-menu-search" }, [
    icon("search", 18),
    h("input", {
      type: "search", class: "n-menu-search-input", placeholder: model.placeholder,
      "aria-label": model.placeholder, autocomplete: "off", autocapitalize: "off", spellcheck: "false",
      hooks: { create: (el) => { el.value = model.query; } },
      on: { input: (event) => update(event.currentTarget.value) },
    }),
    h("span", { class: "n-menu-count", role: "status" }, String(model.filtered.length)),
    model.query ? h("button", {
      type: "button", "aria-label": "Clear search",
      on: { click: (event) => {
        const input = event.currentTarget.parentElement.querySelector("input");
        input.value = "";
        input.focus({ preventScroll: true });
        update("");
      } },
    }, icon("x", 18)) : null,
  ]);
}

/**
 * @param {DropdownNode} node
 * @param {DropdownModel} model
 * @param {RenderCtx} ctx
 * @param {{ close: () => void, actions: VElement[], rows: import("./h.js").VChild[], settings: import("./h.js").VSlot[] }} parts
 */
export function pickerSheet(node, model, ctx, parts) {
  const panel = model.sidePanel;
  const expanded = Boolean(panel && ctx.state.dropdown?.settings);
  const active = panel?.items?.find((item) => item.active)?.label;
  const title = panel?.subtitle || node.label;
  const caption = expanded ? "Back to list" : active || panel?.title;
  const toggle = () => {
    if (ctx.state.dropdown) ctx.state.dropdown.settings = !expanded;
    ctx.requestRender();
  };
  const reveal = (/** @type {HTMLElement} */ el) => {
    const open = ctx.state.dropdown;
    if (!open?.reveal || expanded) return;
    if (!open.preview || open.highlight === 0) {
      el.scrollTop = 0;
      el.parentElement?.scrollTo({ top: 0 });
    } else {
      el.querySelector(".is-highlight")?.scrollIntoView({ block: "nearest" });
    }
    open.reveal = false;
  };
  return h("div", {
    key: `menu-${node.id}`, class: "n-menu-layer is-sheet", role: "dialog",
    "aria-modal": "true", "aria-label": title,
  }, [
    h("div", { class: "n-menu-backdrop", on: { click: parts.close } }),
    h("div", { key: "picker", class: "n-menu n-sheet n-picker", tabindex: "-1" }, [
      h("div", { class: "n-picker-head", on: swipeHandlers("down", parts.close) }, [
        h("div", { class: "n-sheet-handle", "aria-hidden": "true" }),
        h(panel ? "button" : "div", {
          class: "n-picker-current", type: panel ? "button" : undefined,
          "aria-expanded": panel ? String(expanded) : undefined,
          "aria-label": panel ? [expanded ? "Back to list" : panel.title, title, active].filter(Boolean).join(", ") : undefined,
          on: { click: panel ? toggle : undefined },
        }, [
          h("span", { class: "n-menu-text" }, [
            caption ? h("span", { class: "n-menu-sub" }, caption) : null,
            h("span", { class: "n-truncate" }, title),
          ]),
          panel ? icon(expanded ? "chevron-up" : "chevron-down", 16) : null,
        ]),
        ...parts.actions,
        h("button", { type: "button", "aria-label": "Close", on: { click: parts.close } }, icon("x", 21)),
      ]),
      h("div", { class: "n-menu-main", hidden: expanded }, [
        search(model, ctx),
        model.hasRail ? filters(node, model, ctx) : null,
        h("div", { class: "n-menu-list n-scrollbar", hooks: { create: reveal, update: reveal } }, [
          !model.filtered.length ? h("div", { class: "n-menu-empty" }, "No matches") : null,
          parts.rows,
        ]),
      ]),
      expanded && panel ? h("div", { class: "n-picker-settings n-scrollbar" }, [
        h("div", { class: "n-menu-group" }, panel.title),
        parts.settings,
      ]) : null,
    ]),
  ]);
}
