import { cx, h, px } from "./h.js";
import { icon } from "../icons.js";
import { toneDot } from "../theme.js";
import { isPickerSheet, pickerItem, pickerSheet } from "./picker-sheet.js";
import { keepFocus } from "./controls.js";
import { DRAWER_BREAKPOINT, swipeHandlers } from "../mobile.js";

/**
 * @typedef {import("./h.js").VChild} VChild
 * @typedef {import("./h.js").VElement} VElement
 * @typedef {import("./index.js").RenderCtx} RenderCtx
 * @typedef {import("../types.js").DropdownNode} DropdownNode
 * @typedef {import("../types.js").DropdownAction} DropdownAction
 * @typedef {import("../types.js").DropdownItem} DropdownItem
 * @typedef {import("../types.js").DropdownSidePanel} DropdownSidePanel
 * @typedef {import("../types.js").ButtonVariant} ButtonVariant
 * @typedef {import("../state.js").ClientState} ClientState
 *
 * @typedef {{ name: string, icon: string | null }} DropdownGroup
 * @typedef {{
 *   searchable: boolean,
 *   placeholder: string,
 *   groups: DropdownGroup[],
 *   hasRail: boolean,
 *   hasPinnable: boolean,
 *   selectedGroup: string | null,
 *   filtered: DropdownItem[],
 *   footer: DropdownItem[],
 *   query: string,
 *   sidePanel: DropdownSidePanel | null,
 *   headerAction: DropdownAction | null,
 *   railActions: DropdownAction[],
 * }} DropdownModel
 */

export const SEARCH_THRESHOLD = 8;
export const VISIBLE_LIMIT = 100;
const MENU_MARGIN = 10;
const MENU_GAP = 6;

/**
 * @param {DropdownItem[]} items
 * @returns {DropdownGroup[]}
 */
export function collectGroups(items) {
  /** @type {DropdownGroup[]} */
  const groups = [];
  for (const item of items) {
    const name = item.group?.trim() ? item.group : null;
    if (name && !groups.some((group) => group.name === name)) groups.push({ name, icon: item.group_icon ?? null });
  }
  return groups;
}

/**
 * @param {DropdownItem[]} items
 * @param {boolean} hasRail
 * @returns {{ body: DropdownItem[], footer: DropdownItem[] }}
 */
export function splitFooterItems(items, hasRail) {
  if (!hasRail) return { body: items, footer: [] };
  /** @type {DropdownItem[]} */
  const body = [];
  /** @type {DropdownItem[]} */
  const footer = [];
  for (const item of items) {
    if (!item.group && item.divider === "before") footer.push(item);
    else body.push(item);
  }
  return { body, footer };
}

/**
 * @param {DropdownItem} item
 * @param {string[]} tokens
 * @returns {boolean}
 */
function matchesTokens(item, tokens) {
  const haystacks = [
    item.label, item.subtitle, item.badge, item.group, item.subgroup,
    item.detail?.identifier, item.detail?.description, ...(item.detail?.tags ?? []),
  ].map((part) => part?.toLowerCase() ?? "");
  return tokens.every((token) => haystacks.some((part) => part.includes(token)));
}

/**
 * @param {DropdownItem} item
 * @returns {boolean}
 */
export function isItemPinned(item) {
  return item.pin?.pinned === true;
}

/**
 * @param {DropdownItem} item
 * @returns {{ group: string | null, icon: string | null }}
 */
export function rowSection(item) {
  if (isItemPinned(item)) return { group: "Pinned", icon: "star" };
  const sub = item.subgroup?.trim() ? item.subgroup : null;
  const group = sub ?? (item.group?.trim() ? item.group : null);
  const headerIcon = sub ? (item.subgroup_icon ?? item.group_icon) : item.group_icon;
  return { group, icon: headerIcon ?? null };
}

/**
 * @param {DropdownItem[]} items
 * @param {string} query
 * @param {string | null} selectedGroup
 * @returns {DropdownItem[]}
 */
export function filterItems(items, query, selectedGroup) {
  const tokens = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
  /** @type {DropdownItem[]} */
  const pinned = [];
  /** @type {DropdownItem[]} */
  const unpinned = [];
  for (const item of items) {
    if (selectedGroup !== null && item.group !== selectedGroup) continue;
    if (tokens.length > 0 && !matchesTokens(item, tokens)) continue;
    if (isItemPinned(item)) pinned.push(item);
    else unpinned.push(item);
  }
  return [...pinned, ...unpinned];
}

/**
 * @returns {string | null}
 */
export function defaultGroup() {
  return null;
}

/**
 * @param {DropdownNode} node
 * @param {ClientState} state
 * @returns {DropdownModel}
 */
export function dropdownModel(node, state) {
  const items = node.items ?? [];
  const hasPinnable = items.some((item) => item.pin !== null && item.pin !== undefined);
  const searchable = Boolean(node.search_placeholder) || items.length > SEARCH_THRESHOLD || hasPinnable;
  const groups = collectGroups(items);
  const hasRail = searchable && groups.length > 0;
  const { body, footer } = splitFooterItems(items, hasRail);
  let selectedGroup = defaultGroup();
  if (state.dropdownGroups.has(node.id)) {
    const choice = state.dropdownGroups.get(node.id) ?? null;
    selectedGroup = choice === null || groups.some((group) => group.name === choice) ? choice : selectedGroup;
  }
  const query = state.dropdown?.id === node.id ? state.dropdown.query : "";
  const sidePanel =
    node.side_panel && ((node.side_panel.items ?? []).length > 0 || (node.side_panel.footer_picker?.options ?? []).length > 0)
      ? node.side_panel
      : null;
  const headerAction = node.header_action ?? null;
  const railActions = node.rail_actions ?? [];
  return { searchable, placeholder: node.search_placeholder ?? "Search…", groups, hasRail, hasPinnable, selectedGroup, filtered: filterItems(body, query, selectedGroup), footer, query, sidePanel, headerAction, railActions };
}

/**
 * @param {ButtonVariant | undefined} variant
 * @param {DropdownModel} model
 * @returns {number | null}
 */
export function menuWidth(variant, model) {
  const extra = model.sidePanel ? 196 : 0;
  const secondary = (variant ?? "secondary") === "secondary";
  if (model.hasRail) return (secondary ? 460 : 400) + extra;
  if (model.searchable) return (secondary ? 440 : 360) + extra;
  if (model.sidePanel) return 280 + extra;
  return null;
}

/**
 * @param {DropdownItem} item
 * @param {string} surfaceId
 * @returns {import("../types.js").UiActionReq}
 */
function itemRequest(item, surfaceId) {
  return { surface_id: surfaceId, plugin_id: item.plugin_id ?? "", service: item.service ?? "", action_id: item.action_id ?? "", payload: item.payload ?? null };
}

/**
 * @param {DropdownAction} action
 * @returns {import("../types.js").UiActionReq}
 */
function actionRequest(action) {
  return { surface_id: action.id, plugin_id: action.plugin_id ?? "", service: action.service ?? "", action_id: action.action_id, payload: action.payload ?? null };
}

/**
 * @param {DropdownAction} action
 * @param {RenderCtx} ctx
 * @param {MouseEvent} event
 */
function triggerDropdownAction(action, ctx, event) {
  event.stopPropagation();
  if (ctx.state.pendingActions.has(action.id)) return;
  if (!action.keep_open) {
    if (ctx.state.dropdown?.inDrawer) ctx.closeDrawers();
    ctx.state.dropdown = null;
    ctx.requestRender();
  }
  void ctx.dispatch(actionRequest(action));
}

/**
 * @param {DropdownAction} action
 * @param {RenderCtx} ctx
 * @returns {VElement}
 */
function headerActionButton(action, ctx, size = 13) {
  const pending = ctx.state.pendingActions.has(action.id);
  const spinning = pending && Boolean(action.spin_while_pending);
  return h(
    "button",
    {
      type: "button",
      class: cx("n-menu-header-btn", spinning && "is-spinning", pending && "is-pending"),
      title: action.tooltip,
      "aria-label": action.tooltip,
      disabled: pending,
      on: {
        mousedown: keepFocus,
        click: (/** @type {MouseEvent} */ event) => triggerDropdownAction(action, ctx, event),
      },
    },
    icon(action.icon, size),
  );
}

/**
 * @param {DropdownAction} action
 * @param {RenderCtx} ctx
 * @returns {VElement}
 */
function railActionButton(action, ctx) {
  const pending = ctx.state.pendingActions.has(action.id);
  const spinning = pending && Boolean(action.spin_while_pending);
  return h(
    "button",
    {
      type: "button",
      class: cx("n-rail-action", spinning && "is-spinning", pending && "is-pending"),
      title: action.tooltip,
      "aria-label": action.tooltip,
      disabled: pending,
      on: {
        mousedown: keepFocus,
        click: (/** @type {MouseEvent} */ event) => triggerDropdownAction(action, ctx, event),
      },
    },
    icon(action.icon, 15),
  );
}

/**
 * @param {DropdownAction} action
 * @param {RenderCtx} ctx
 * @returns {VElement}
 */
function fallbackActionItem(action, ctx) {
  const pending = ctx.state.pendingActions.has(action.id);
  const spinning = pending && Boolean(action.spin_while_pending);
  return h(
    "div",
    {
      class: cx("n-menu-item", "n-menu-fallback-action", pending && "is-disabled"),
      role: "option",
      "aria-disabled": pending ? "true" : undefined,
      on: pending
        ? {}
        : {
            click: (/** @type {MouseEvent} */ event) => triggerDropdownAction(action, ctx, event),
          },
    },
    [
      icon(action.icon, 13, { class: cx("n-menu-icon", spinning && "is-spinning") }),
      h("span", { class: "n-menu-text" }, h("span", { class: "n-menu-label" }, action.tooltip)),
    ],
  );
}

/**
 * @param {DropdownNode} node
 * @param {RenderCtx} ctx
 * @param {boolean} inDrawer
 */
function toggleDropdown(node, ctx, inDrawer) {
  if (ctx.state.dropdown?.id === node.id) {
    ctx.state.dropdown = null;
    ctx.requestRender();
    return;
  }
  ctx.state.contextMenu = null;
  ctx.state.dropdown = { id: node.id, inDrawer, query: "", highlight: 0, reveal: true };
  const initial = dropdownModel(node, ctx.state);
  const visible = initial.filtered.slice(0, VISIBLE_LIMIT);
  const active = isPickerSheet(node, ctx) ? -1 : visible.findIndex((item) => item.active && !item.disabled);
  ctx.state.dropdown.highlight = active >= 0 ? active : Math.max(0, visible.findIndex((item) => !item.disabled));
  ctx.requestRender();
  const onOpen = node.on_open_action ?? null;
  if (onOpen && !ctx.state.pendingActions.has(onOpen.id)) {
    void ctx.dispatch(actionRequest(onOpen), { background: true });
  }
}

/**
 * @param {DropdownNode} node
 * @param {RenderCtx} ctx
 * @returns {VElement}
 */
export function renderDropdown(node, ctx) {
  const open = ctx.state.dropdown?.id === node.id;
  if (open) ctx.portalDropdown = node;
  const inDrawer = ctx.inDrawer;
  const profile = node.trigger_style === "profile";
  const label = node.label.trim();
  const on = {
    mousedown: keepFocus,
    click: (/** @type {MouseEvent} */ event) => {
      event.stopPropagation();
      toggleDropdown(node, ctx, inDrawer);
    },
  };
  const common = {
    title: label || undefined, type: "button", "data-dd-trigger": node.id,
    "aria-haspopup": isPickerSheet(node, ctx) ? "dialog" : "listbox", "aria-expanded": String(open), on,
  };
  if (node.variant === "split_menu") {
    return h("button", { ...common, class: "n-btn n-btn-split-menu", "aria-label": label }, icon("chevron-down", 14));
  }
  if (profile) {
    const avatar = h(
      "span",
      { class: "n-dd-avatar" },
      node.avatar ? h("img", { src: ctx.assetUrl("assets/nacho-logo.png"), alt: "" }) : icon("user", 14),
    );
    if (label === "") {
      return h("button", { ...common, class: cx("n-dd-profile-compact", open && "is-open"), "aria-label": "Open menu" }, avatar);
    }
    const subtitle = node.subtitle?.trim();
    return h("button", { ...common, class: cx("n-dd-profile", open && "is-open") }, [
      avatar,
      h("span", { class: "n-dd-profile-text" }, [
        h("span", { class: "n-dd-profile-label" }, label),
        subtitle
          ? h("span", { class: "n-dd-profile-sub" }, [
              node.status_tone ? h("span", { class: "n-dot", style: { width: "5px", height: "5px", background: toneDot(node.status_tone) } }) : null,
              h("span", { class: "n-truncate" }, subtitle),
            ])
          : null,
      ]),
      icon("chevrons-up-down", 13, { class: "n-dd-chevron" }),
    ]);
  }
  const secondary = (node.variant ?? "secondary") === "secondary";
  const subtitle = node.subtitle?.trim();
  const caption = subtitle ? `${label} ${subtitle}` : label;
  return h("button", {
    ...common,
    class: cx("n-dd-trigger", secondary ? "is-secondary" : "is-ghost", open && "is-open"),
    title: caption || undefined,
    "aria-label": subtitle ? caption : undefined,
  }, [
    h("span", { class: "n-dd-trigger-left" }, [
      node.icon ? icon(node.icon, 13, { class: "n-dd-trigger-icon" }) : null,
      h("span", { class: "n-truncate" }, node.label),
      subtitle ? h("span", { class: "n-dd-trigger-sub n-truncate" }, subtitle) : null,
    ]),
    icon("chevron-down", 12, { class: "n-dd-chevron" }),
  ]);
}

/**
 * @param {DropdownItem | undefined} item
 * @param {boolean} above
 * @returns {VElement | null}
 */
function detailLine(item, above) {
  const detail = item?.detail;
  if (!item || !detail) return null;
  const meta = detail.description?.trim();
  return h("div", {
    key: "detail",
    class: cx("n-menu-detail", "n-scrollbar", above && "is-above"),
    role: "status",
    "aria-atomic": "true",
  }, [
    item.icon ? icon(item.icon, 13) : null,
    h("span", { class: "n-detail-title" }, item.label),
    meta && meta !== item.label ? h("span", { class: "n-detail-meta n-truncate" }, meta) : null,
  ]);
}

/** @param {DropdownItem} item @param {RenderCtx} ctx */
function pinButton(item, ctx, size = 12) {
  const pin = item.pin;
  if (!pin) return null;
  return h(
    "button",
    {
      type: "button",
      class: cx("n-menu-pin", pin.pinned && "is-pinned"),
      title: pin.pinned ? "Unpin" : "Pin",
      "aria-label": pin.pinned ? `Unpin ${item.label}` : `Pin ${item.label}`,
      on: {
        mousedown: keepFocus,
        click: (/** @type {MouseEvent} */ event) => {
          event.stopPropagation();
          void ctx.dispatch({
            surface_id: `pin-${item.id}`,
            plugin_id: item.plugin_id ?? "",
            service: item.service ?? "",
            action_id: pin.action_id ?? "",
            payload: pin.payload ?? null,
          });
        },
      },
    },
    icon("star", size),
  );
}

/** @param {DropdownItem} item @param {RenderCtx} ctx */
function chooseItem(item, ctx) {
  if (ctx.state.dropdown?.inDrawer) ctx.closeDrawers();
  ctx.state.dropdown = null;
  ctx.requestRender();
  void ctx.dispatch(itemRequest(item, item.id));
}

/**
 * @param {DropdownItem} item
 * @param {number} index
 * @param {boolean} highlighted
 * @param {boolean} preview
 * @param {RenderCtx} ctx
 * @returns {VElement}
 */
function menuItem(item, index, highlighted, preview, ctx) {
  const danger = item.tone === "danger";
  const accent = item.active || item.tone === "accent";
  const badge = item.badge?.trim();
  const subtitle = item.subtitle?.trim();
  return h(
    "div",
    {
      key: item.id,
      class: cx("n-menu-item", item.active && "is-active", highlighted && "is-highlight", danger && "is-danger", accent && "is-accent", item.disabled && "is-disabled"),
      role: "option",
      "aria-selected": item.active ? "true" : "false",
      "aria-disabled": item.disabled ? "true" : undefined,
      "data-index": index >= 0 ? String(index) : undefined,
      "data-detail": item.detail ? "true" : undefined,
      on: {
        pointermove: preview ? (/** @type {PointerEvent} */ event) => {
          const open = ctx.state.dropdown;
          if (!open || item.disabled || event.pointerType === "touch" || (open.preview && open.highlight === index)) return;
          open.preview = true;
          open.highlight = index;
          open.reveal = false;
          ctx.requestRender();
        } : undefined,
        click: item.disabled ? undefined : (/** @type {MouseEvent} */ event) => {
          event.stopPropagation();
          chooseItem(item, ctx);
        },
      },
    },
    [
      item.icon ? icon(item.icon, 13, { class: "n-menu-icon" }) : null,
      h("span", { class: "n-menu-text" }, [h("span", { class: "n-menu-label" }, item.label), subtitle ? h("span", { class: "n-menu-sub" }, subtitle) : null]),
      badge ? h("span", { class: "n-menu-badge" }, badge) : null,
      item.active ? icon("check", 13, { class: "n-menu-check" }) : null,
      pinButton(item, ctx),
    ],
  );
}

/**
 * @param {DropdownModel} model
 * @param {RenderCtx} ctx
 * @returns {VChild[]}
 */
function menuRows(model, ctx, picker = false) {
  const open = ctx.state.dropdown;
  const limit = picker ? open?.limit ?? VISIBLE_LIMIT : VISIBLE_LIMIT;
  const highlight = open?.highlight ?? -1;
  const preview = model.filtered.some((item) => item.detail);
  /** @type {VChild[]} */
  const rows = [];
  /** @type {string | null} */
  let currentGroup = null;
  model.filtered.slice(0, limit).forEach((item, index) => {
    const divider = item.divider === "before";
    if (divider && rows.length > 0) rows.push(h("div", { class: "n-menu-divider", role: "separator" }));
    const { group, icon: headerIcon } = rowSection(item);
    if (group !== currentGroup) {
      if ((group || currentGroup) && rows.length > 0 && !divider) rows.push(h("div", { class: "n-menu-divider", role: "separator" }));
      if (group) rows.push(h("div", { class: "n-menu-group" }, [headerIcon ? icon(headerIcon, 12) : null, h("span", { class: "n-truncate" }, group)]));
      currentGroup = group;
    }
    rows.push(picker
      ? pickerItem(item, () => chooseItem(item, ctx), pinButton(item, ctx, 16), open?.preview && index === highlight)
      : menuItem(item, index, index === highlight, preview, ctx));
  });
  if (picker && open && model.filtered.length > limit) {
    rows.push(h("button", {
      class: "n-picker-more", type: "button",
      on: { click: () => {
        open.limit = limit + VISIBLE_LIMIT;
        ctx.requestRender();
      } },
    }, `Show more (${model.filtered.length - limit} remaining)`));
  } else if (!picker && model.filtered.length > VISIBLE_LIMIT) {
    rows.push(h("div", { class: "n-menu-more" }, `Type to filter ${model.filtered.length - VISIBLE_LIMIT} more…`));
  }
  return rows;
}

/**
 * @param {DropdownModel} model
 * @param {RenderCtx} ctx
 * @returns {VElement}
 */
function mainColumn(model, ctx) {
  const empty = "No matches";
  const reveal = (/** @type {HTMLElement} */ el) => {
    const open = ctx.state.dropdown;
    if (!open?.reveal) return;
    const active = el.querySelector(".n-menu-item.is-highlight");
    if (active instanceof HTMLElement) active.scrollIntoView({ block: "nearest" });
    open.reveal = false;
  };
  const list =
    model.filtered.length === 0
      ? h("div", { class: "n-menu-empty" }, empty)
      : h(
          "div",
          {
            class: cx("n-menu-list", "n-scrollbar", model.filtered.length > SEARCH_THRESHOLD && "is-tall"),
            role: "listbox",
            tabindex: model.searchable ? "-1" : "0",
            hooks: { create: reveal, update: reveal },
          },
          menuRows(model, ctx),
        );
  const fallbackActions = model.hasRail ? [] : model.railActions;
  const hasFooter = model.footer.length > 0 || fallbackActions.length > 0;
  return h("div", { class: "n-menu-main" }, [
    model.searchable
      ? h("div", { class: "n-menu-search" }, [
          icon("search", 13),
          h("input", {
            class: "n-menu-search-input",
            type: "search",
            placeholder: model.placeholder,
            "aria-label": model.placeholder,
            autocomplete: "off",
            spellcheck: "false",
            on: {
              input: (/** @type {Event} */ event) => {
                const open = ctx.state.dropdown;
                if (!open) return;
                open.query = /** @type {HTMLInputElement} */ (event.currentTarget).value;
                open.highlight = 0;
                open.preview = true;
                open.reveal = true;
                ctx.requestRender();
              },
            },
            hooks: {
              create: (el) => {
                el.value = model.query;
                if (!ctx.viewport.coarse) el.focus({ preventScroll: true });
              },
            },
          }),
          h("span", { class: "n-menu-count" }, String(model.filtered.length)),
          model.headerAction ? headerActionButton(model.headerAction, ctx) : null,
          !ctx.viewport.coarse ? h("kbd", { class: "n-menu-key" }, "Esc") : null,
        ])
      : null,
    list,
    hasFooter
      ? h("div", { class: "n-menu-footer" }, [
          ...model.footer.map((item) => menuItem(item, -1, false, false, ctx)),
          ...fallbackActions.map((action) => fallbackActionItem(action, ctx)),
        ])
      : null,
  ]);
}

/**
 * @param {DropdownNode} node
 * @param {DropdownModel} model
 * @param {RenderCtx} ctx
 * @returns {VElement}
 */
function groupRail(node, model, ctx) {
  /**
   * @param {string | null} group
   * @param {string} iconName
   * @param {string} tooltip
   */
  const tab = (group, iconName, tooltip) =>
    h(
      "button",
      {
        type: "button",
        class: cx("n-rail-tab", model.selectedGroup === group && "is-active"),
        title: tooltip,
        "aria-label": tooltip,
        "aria-pressed": String(model.selectedGroup === group),
        on: {
          mousedown: keepFocus,
          click: (/** @type {MouseEvent} */ event) => {
            event.stopPropagation();
            ctx.state.dropdownGroups.set(node.id, group);
            if (ctx.state.dropdown) {
              ctx.state.dropdown.highlight = 0;
              ctx.state.dropdown.reveal = true;
            }
            ctx.requestRender();
          },
        },
      },
      icon(iconName, 15),
    );
  return h("div", { class: "n-rail" }, [
    tab(null, "layout-grid", "All"),
    ...model.groups.map((group) => tab(group.name, group.icon ?? "sparkles", group.name)),
    model.railActions.length > 0 ? h("div", { class: "n-rail-spacer", "aria-hidden": "true" }) : null,
    model.railActions.length > 0
      ? h("div", { class: "n-rail-actions" }, model.railActions.map((action) => railActionButton(action, ctx)))
      : null,
  ]);
}

/**
 * @param {DropdownSidePanel} panel
 * @param {RenderCtx} ctx
 * @returns {VElement}
 */
function sidePanel(panel, ctx) {
  const subtitle = panel.subtitle?.trim();
  const items = panel.items ?? [];
  const footer = panel.footer_picker && (panel.footer_picker.options ?? []).length > 0 ? panel.footer_picker : null;
  return h("div", { class: "n-menu-side" }, [
    items.length > 0
      ? h("div", { class: "n-menu-side-top" }, [
          h("div", { class: "n-menu-side-head" }, [
            h("span", { class: "n-menu-side-title" }, panel.title),
            subtitle ? h("span", { class: "n-menu-side-sub" }, subtitle) : null,
          ]),
          h(
            "div",
            { class: "n-menu-side-list" },
            items.map((item) =>
              h(
                "div",
                {
                  tabindex: item.disabled ? "-1" : "0",
                  class: cx("n-menu-side-item", item.active && "is-active", item.disabled && "is-disabled", item.tone === "danger" && "is-danger"),
                  role: "option",
                  "aria-selected": item.active ? "true" : "false",
                  on: item.disabled
                    ? {}
                    : {
                        keydown: (/** @type {KeyboardEvent} */ event) => {
                          if (event.key !== "Enter" && event.key !== " ") return;
                          event.preventDefault();
                          void ctx.dispatch(itemRequest(item, item.id));
                        },
                        click: (/** @type {MouseEvent} */ event) => {
                          event.stopPropagation();
                          void ctx.dispatch(itemRequest(item, item.id));
                        },
                      },
                },
                [h("span", { class: "n-truncate" }, item.label), item.active ? icon("check", 13, { class: "n-menu-check" }) : null],
              ),
            ),
          ),
        ])
      : null,
    footer ? sideFooterPicker(footer, ctx, items.length > 0) : null,
  ]);
}

/**
 * @param {import("../types.js").DropdownSegmentPicker} picker
 * @param {RenderCtx} ctx
 * @param {boolean} hasTop
 * @returns {VElement}
 */
function sideFooterPicker(picker, ctx, hasTop) {
  const options = picker.options ?? [];
  const active = options.find((opt) => opt.active) ?? options[0] ?? null;
  return h("div", { class: cx("n-menu-side-footer", hasTop && "has-top") }, [
    h("div", { class: "n-seg-title" }, picker.title),
    h(
      "div",
      { class: "n-seg-bar", role: "radiogroup", "aria-label": picker.title },
      options.map((opt) =>
        h(
          "button",
          {
            type: "button",
            class: cx("n-seg-btn", opt.active && "is-active", opt.disabled && "is-disabled"),
            role: "radio",
            "aria-checked": opt.active ? "true" : "false",
            "aria-label": opt.label,
            title: opt.label,
            disabled: Boolean(opt.disabled),
            on: opt.disabled
              ? {}
              : {
                  click: (/** @type {MouseEvent} */ event) => {
                    event.stopPropagation();
                    void ctx.dispatch({
                      surface_id: opt.id,
                      service: opt.service ?? "",
                      plugin_id: opt.plugin_id ?? "",
                      action_id: opt.action_id ?? "",
                      payload: opt.payload ?? {},
                    });
                  },
                },
          },
          [icon(opt.icon, 13)],
        ),
      ),
    ),
    active
      ? h("div", { class: "n-seg-meta" }, [
          h("div", { class: "n-seg-label" }, active.label),
          active.description ? h("div", { class: "n-seg-desc" }, active.description) : null,
        ])
      : null,
  ]);
}

/**
 * @param {Element} menu
 * @param {DropdownNode} node
 */
function positionMenu(menu, node) {
  const el = /** @type {HTMLElement} */ (menu);
  const trigger = document.querySelector(`[data-dd-trigger="${CSS.escape(node.id)}"]`);
  if (!trigger || window.innerWidth < DRAWER_BREAKPOINT) return;
  const rect = trigger.getBoundingClientRect();
  const width = el.offsetWidth;
  const height = el.offsetHeight;
  const vw = window.innerWidth;
  const vh = window.innerHeight;
  const left = Math.min(Math.max(MENU_MARGIN, rect.left), Math.max(MENU_MARGIN, vw - width - MENU_MARGIN));
  const below = rect.bottom + MENU_GAP;
  const above = rect.top - MENU_GAP - height;
  const prefersTop = node.placement === "top";
  let top = prefersTop ? above : below;
  if (prefersTop && top < MENU_MARGIN && below + height <= vh - MENU_MARGIN) top = below;
  if (!prefersTop && top + height > vh - MENU_MARGIN && above >= MENU_MARGIN) top = above;
  top = Math.min(Math.max(MENU_MARGIN, top), Math.max(MENU_MARGIN, vh - height - MENU_MARGIN));
  el.style.left = `${Math.round(left)}px`;
  el.style.top = `${Math.round(top)}px`;
  el.style.setProperty("--n-menu-origin", top < rect.top ? "bottom" : "top");
}

/**
 * @param {DropdownNode} node
 * @param {DropdownModel} model
 * @param {RenderCtx} ctx
 * @param {() => void} close
 */
function renderPicker(node, model, ctx, close) {
  const actions = model.railActions.map((action) => headerActionButton(action, ctx, 15));
  if (model.headerAction) actions.unshift(headerActionButton(model.headerAction, ctx, 15));
  const rows = menuRows(model, ctx, true);
  for (const item of model.footer) rows.push(pickerItem(item, () => chooseItem(item, ctx)));
  const panel = model.sidePanel;
  const settings = (panel?.items ?? []).map((item) =>
    pickerItem(item, () => { void ctx.dispatch(itemRequest(item, item.id)); }),
  );
  const footer = panel?.footer_picker;
  if (footer?.options?.length) settings.push(sideFooterPicker(footer, ctx, settings.length > 0));
  return pickerSheet(node, model, ctx, { close, actions, rows, settings });
}

/**
 * @param {DropdownNode} node
 * @param {RenderCtx} ctx
 * @returns {VElement}
 */
export function renderDropdownMenu(node, ctx) {
  const model = dropdownModel(node, ctx.state);
  const open = ctx.state.dropdown;
  const picker = isPickerSheet(node, ctx);
  const limit = picker ? open?.limit ?? VISIBLE_LIMIT : VISIBLE_LIMIT;
  if (open && (open.highlight >= Math.min(model.filtered.length, limit) || model.filtered[open.highlight]?.disabled)) {
    open.highlight = Math.max(0, model.filtered.slice(0, limit).findIndex((item) => !item.disabled));
  }
  const close = () => {
    ctx.state.dropdown = null;
    ctx.requestRender();
  };
  if (picker) return renderPicker(node, model, ctx, close);
  const sheet = ctx.viewport.width < DRAWER_BREAKPOINT;
  const width = menuWidth(node.variant, model);
  const above = sheet || node.placement === "top";
  const detail = open?.preview ? detailLine(model.filtered[open.highlight], above) : null;
  const animation = node.menu_animation;
  return h("div", { key: `menu-${node.id}`, class: cx("n-menu-layer", sheet && "is-sheet") }, [
    h("div", { class: "n-menu-backdrop", on: { click: close, contextmenu: (/** @type {MouseEvent} */ event) => { event.preventDefault(); close(); } } }),
    h(
      "div",
      {
        tabindex: "-1",
        class: cx("n-menu", sheet && "n-sheet", animation && "n-anim", animation && `n-anim-${animation.kind.replace(/_/g, "-")}`),
        style: {
          width: sheet ? undefined : px(width),
          "min-width": sheet || width ? undefined : "232px",
          "max-width": sheet || width ? undefined : "300px",
          "animation-duration": animation ? `${Math.max(16, animation.duration_ms)}ms` : undefined,
        },
        on: sheet ? swipeHandlers("down", close) : {},
        hooks: { create: (el) => positionMenu(el, node), update: (el) => positionMenu(el, node) },
      },
      [
        sheet ? h("div", { class: "n-sheet-handle", "aria-hidden": "true" }) : null,
        above ? detail : null,
        h("div", { key: "split", class: cx("n-menu-split", (model.hasRail || model.sidePanel) && "has-split") }, [
          model.hasRail ? groupRail(node, model, ctx) : null,
          mainColumn(model, ctx),
          model.sidePanel ? sidePanel(model.sidePanel, ctx) : null,
        ]),
        above ? null : detail,
      ],
    ),
  ]);
}

/**
 * @param {DropdownNode} node
 * @param {RenderCtx} ctx
 * @param {KeyboardEvent} event
 * @returns {boolean}
 */
export function handleDropdownKey(node, ctx, event) {
  const open = ctx.state.dropdown;
  if (!open || open.id !== node.id) return false;
  const model = dropdownModel(node, ctx.state);
  const picker = isPickerSheet(node, ctx);
  if (picker && event.key !== "Escape" && ((open.settings && model.sidePanel) ||
      (event.target instanceof Element && event.target.closest("button")))) return false;
  const count = Math.min(model.filtered.length, picker ? open.limit ?? VISIBLE_LIMIT : VISIBLE_LIMIT);
  if (event.key === "Escape") {
    ctx.state.dropdown = null;
  } else if ((event.key === "ArrowDown" || event.key === "ArrowUp") && count > 0) {
    open.preview = true;
    open.reveal = true;
    const step = event.key === "ArrowDown" ? 1 : -1;
    for (let i = 0; i < count; i++) {
      open.highlight = (open.highlight + step + count) % count;
      if (!model.filtered[open.highlight].disabled) break;
    }
  } else if (event.key === "Enter") {
    if (event.target instanceof Element && event.target.closest("button") && !event.target.closest("[data-dd-trigger]")) return false;
    const item = model.filtered[open.highlight];
    if (!item || item.disabled) return false;
    if (open.inDrawer) ctx.closeDrawers();
    ctx.state.dropdown = null;
    void ctx.dispatch(itemRequest(item, item.id));
  } else {
    return false;
  }
  event.preventDefault();
  ctx.requestRender();
  return true;
}
