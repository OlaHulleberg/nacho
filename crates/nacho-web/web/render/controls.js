import { holdMenuHandlers, consumedHold } from "../mobile.js";
import { openHoldMenu } from "./hold-menu.js";
import { cx, h } from "./h.js";
import { hoverTitle, renderChildren } from "./index.js";
import { icon } from "../icons.js";
import { toneFg } from "../theme.js";
import { takeDrafts, clearMaskedFields, collectFields, collectImages, composersAcceptImages, fieldState } from "../state.js";

/**
 * @typedef {import("./h.js").VNode} VNode
 * @typedef {import("./h.js").VChild} VChild
 * @typedef {import("./h.js").VElement} VElement
 * @typedef {import("./index.js").RenderCtx} RenderCtx
 * @typedef {import("../types.js").UiNode} UiNode
 * @typedef {import("../types.js").ButtonVariant} ButtonVariant
 * @typedef {import("../types.js").ActionButtonNode} ActionButtonNode
 * @typedef {import("../types.js").ListItemNode} ListItemNode
 * @typedef {import("../types.js").ToggleSwitchNode} ToggleSwitchNode
 * @typedef {import("../types.js").CollapsibleNode} CollapsibleNode
 * @typedef {import("../types.js").TextInputNode} TextInputNode
 */

const COLLAPSE_MS = 120;

/**
 * @param {unknown} value
 * @returns {Record<string, unknown>}
 */
export function objectPayload(value) {
  return value !== null && typeof value === "object" && !Array.isArray(value) ? { .../** @type {Record<string, unknown>} */ (value) } : {};
}

/**
 * @param {string} meta
 * @returns {[string, string] | null}
 */
export function parseDiffTrailing(meta) {
  const parts = meta.trim().split(/\s+/);
  if (parts.length !== 2) return null;
  const [add, del] = parts;
  return /^\+\d+$/.test(add) && /^-\d+$/.test(del) ? [add, del] : null;
}

/**
 * @param {string | null | undefined} raw
 * @returns {VChild | null}
 */
export function trailing(raw) {
  const meta = raw?.trim();
  if (!meta) return null;
  if (meta === "ok") return icon("check", 13, { class: "n-trailing", color: "var(--nacho-success)" });
  if (meta === "failed") return icon("x", 13, { class: "n-trailing", color: "var(--nacho-danger)" });
  const diff = parseDiffTrailing(meta);
  if (diff) return h("span", { class: "n-trailing n-diffstat" }, [h("span", { class: "n-add" }, diff[0]), h("span", { class: "n-del" }, diff[1])]);
  return h("span", { class: "n-trailing n-trailing-text" }, meta);
}

/** @param {MouseEvent} event */
export function keepFocus(event) {
  event.preventDefault();
}

/**
 * @param {ActionButtonNode} node
 * @param {RenderCtx} ctx
 * @returns {VElement}
 */
function renderActionButton(node, ctx) {
  const variant = node.variant ?? "secondary";
  const circle = variant === "circle_send" || variant === "circle_stop";
  const fieldIds = node.field_ids ?? [];
  const keys = fieldIds.map((id) => ctx.state.draftKeys.get(id) ?? id);
  const tooltip = node.tooltip?.trim() || undefined;
  const label = node.label?.trim() || null;
  const close = node.icon === "x" && !label && !tooltip;
  const send = variant === "circle_send";
  const busy = (/** @type {Set<string>} */ actions) =>
    actions.has(node.id) || (send && fieldIds.some((id) => actions.has(id)));
  const pending = Boolean(node.loading) || busy(ctx.state.pendingActions);
  const spinning = Boolean(node.loading) || busy(ctx.state.pendingSpinners);
  const disabled = Boolean(node.disabled) || pending;
  const inDrawer = ctx.inDrawer;
  const collectFiles = () => keys.flatMap((id) => ctx.state.files.get(id) ?? []);
  const collectAudio = () => keys.flatMap((id) => ctx.state.audio.get(id) ?? []);
  const empty = () => send && fieldIds.length > 0 && (
    keys.some((id) => ctx.state.uploading.has(id) || ctx.state.voice?.key === id || ctx.state.attachments.get(id)?.some((item) => item.reading)) ||
    (!collectFiles().length && !collectAudio().length && !Object.values(collectFields(ctx.state, keys)).some((value) => value.trim()) && !collectImages(ctx.state, keys).length)
  );
  const fire = async (/** @type {ActionButtonNode | import("../types.js").DropdownItem} */ target) => {
    if (disabled || busy(ctx.state.pendingActions) || empty()) return;
    if (inDrawer) ctx.closeDrawers();
    let settle;
    let payload = target.payload ?? null;
    if (fieldIds.length > 0) {
      const merged = objectPayload(payload);
      const values = collectFields(ctx.state, keys);
      merged.fields = Object.fromEntries(fieldIds.flatMap((id, i) => Object.hasOwn(values, keys[i]) ? [[id, values[keys[i]]]] : []));
      const images = collectImages(ctx.state, keys);
      const files = collectFiles();
      const audio = collectAudio();
      if (send && files.length) merged.attachments = files;
      if (send && audio.length > 0) merged.audio = audio;
      if (images.length > 0) merged.images = images;
      payload = merged;
      if (send) {
        if (images.length === 0 || composersAcceptImages(ctx.state, keys)) settle = takeDrafts(ctx.state, keys);
        ctx.armTailFollow();
      } else if (!circle) {
        clearMaskedFields(ctx.state, fieldIds);
      }
      ctx.requestRender();
    }
    const accepted = await ctx.dispatch({ surface_id: node.id, plugin_id: target.plugin_id ?? "", service: target.service ?? "", action_id: target.action_id ?? node.action_id, payload });
    if (settle) {
      settle(accepted !== false);
      ctx.requestRender();
    }
  };
  const items = node.hold_menu ?? [];
  const hold = items.length ? holdMenuHandlers(
    button => openHoldMenu(button, items, fire),
    () => !disabled && !empty() && !busy(ctx.state.pendingActions),
  ) : {};
  const baseIcon = circle ? node.icon ?? (variant === "circle_stop" ? "square" : "arrow-up") : node.icon;
  const iconName = spinning ? (baseIcon === "refresh-cw" ? "refresh-cw" : "loader-circle") : baseIcon;
  const iconSize = variant === "circle_stop" || variant === "compact_icon" ? 12 : send ? 16 : 14;
  const iconLabel = node.icon === "x" ? "Close" : node.icon?.includes("<svg") ? undefined : node.icon;
  const name = label ?? tooltip ?? (send ? "Send" : circle ? "Stop" : iconLabel) ?? node.action_id;
  return h(
    "button",
    {
      type: "button",
      class: cx(
        "n-btn", close && "n-modal-close", `n-btn-${variant.replace("_", "-")}`,
        empty() && "is-empty", !circle && !label && "is-icon-only",
        !baseIcon && label && "is-label-only", pending && "is-pending", spinning && "is-spinning",
      ),
      "data-surface-id": node.id,
      title: tooltip ?? label ?? undefined,
      "aria-label": name,
      "aria-busy": pending ? "true" : undefined,
      "aria-disabled": disabled || empty() ? "true" : undefined,
      disabled,
      key: items.length ? JSON.stringify([node.id, keys, items]) : undefined,
      "aria-haspopup": items.length ? "menu" : undefined,
      on: { ...hold, mousedown: keepFocus, click: (event) => {
        event.stopPropagation();
        if (!consumedHold(event)) return fire(node);
      } },
    },
    [iconName ? icon(iconName, iconSize, { class: "n-btn-glyph" }) : null, !circle && label !== null ? h("span", { class: "n-btn-label" }, label) : null],
  );
}

/**
 * @param {ListItemNode} node
 * @param {RenderCtx} ctx
 * @returns {VElement}
 */
function renderListItem(node, ctx) {
  const inDrawer = ctx.inDrawer;
  const badge = node.badge?.trim();
  const subtitle = node.subtitle?.trim();
  return h(
    "button",
    {
      type: "button",
      class: cx("n-li", node.active && "is-active"),
      "aria-current": node.active ? "true" : undefined,
      on: {
        click: (/** @type {MouseEvent} */ event) => {
          event.stopPropagation();
          if (inDrawer) ctx.closeDrawers();
          void ctx.dispatch({ surface_id: node.id, plugin_id: node.plugin_id ?? "", service: node.service ?? "", action_id: node.action_id, payload: node.payload ?? null });
        },
      },
    },
    [
      node.icon ? icon(node.icon, 14, { class: "n-li-icon" }) : null,
      h("span", { class: "n-li-text" }, [h("span", { class: "n-li-title" }, node.title), subtitle ? h("span", { class: "n-li-sub" }, subtitle) : null]),
      badge ? h("span", { class: "n-li-badge" }, badge) : null,
      trailing(node.trailing),
    ],
  );
}

/**
 * @param {ToggleSwitchNode} node
 * @param {RenderCtx} ctx
 * @returns {VElement}
 */
function renderToggle(node, ctx) {
  const checked = node.checked;
  const label = node.label?.trim();
  return h(
    "button",
    {
      type: "button",
      class: cx("n-switch", checked && "is-on"),
      role: "switch",
      "aria-checked": String(checked),
      "aria-label": label ? undefined : node.id,
      on: {
        click: (/** @type {MouseEvent} */ event) => {
          event.stopPropagation();
          const next = !checked;
          const payload = { ...objectPayload(node.payload), checked: next };
          void ctx.dispatch({ surface_id: node.id, plugin_id: node.plugin_id ?? "", service: node.service ?? "", action_id: node.action_id, payload });
        },
      },
    },
    [h("span", { class: "n-switch-track" }, h("span", { class: "n-switch-thumb" })), label ? h("span", { class: "n-switch-label" }, label) : null],
  );
}

/**
 * @param {CollapsibleNode} node
 * @param {RenderCtx} ctx
 * @returns {VElement}
 */
function renderCollapsible(node, ctx) {
  const open = ctx.state.collapsibles.get(node.id) ?? Boolean(node.default_open);
  const reduced = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  const closing = !reduced && !open && ctx.state.collapsing.has(node.id);
  const tone = node.tone ?? "default";
  const subtitle = node.subtitle?.trim();
  const mark = node.icon ? icon(node.icon, 14, {
    class: cx("n-coll-icon", tone !== "default" && "is-toned"),
    color: tone === "default" ? undefined : toneFg(tone),
  }) : null;
  const titleOnly = !node.icon && !subtitle && !node.trailing;
  const chevron = icon("chevron-right", 14, { class: "n-coll-chevron" });
  const label = mark?.attrs["aria-label"];
  const name = [label !== node.title && label, node.title, subtitle, node.trailing].filter(Boolean).join(", ");
  const toggle = () => {
    const next = !open;
    ctx.state.collapsibles.set(node.id, next);
    if (next || reduced) {
      ctx.state.collapsing.delete(node.id);
    } else {
      const stamp = Date.now();
      ctx.state.collapsing.set(node.id, stamp);
      setTimeout(() => {
        if (ctx.state.collapsing.get(node.id) === stamp) {
          ctx.state.collapsing.delete(node.id);
          ctx.requestRender();
        }
      }, COLLAPSE_MS);
    }
    ctx.requestRender();
  };
  const children = node.children ?? [];
  return h("div", { class: cx("n-coll", open && "is-open"), "data-label-id": titleOnly && !open ? node.id : undefined }, [
    h(
      "button",
      {
        type: "button",
        class: "n-coll-head",
        title: hoverTitle(ctx, label),
        "aria-label": name || undefined,
        "aria-expanded": String(open),
        on: {
          click: (/** @type {MouseEvent} */ event) => {
            event.stopPropagation();
            toggle();
          },
        },
      },
      [
        h("span", { class: "n-coll-left" }, [
          titleOnly ? null : chevron,
          mark,
          h("span", { class: "n-coll-title", style: { color: toneFg(tone) } }, node.title),
          subtitle ? h("span", { class: "n-coll-sub" }, subtitle) : null,
          titleOnly ? chevron : null,
        ]),
        trailing(node.trailing),
      ],
    ),
    (open || closing) && children.length > 0
      ? h("div", { key: "body", inert: closing, class: cx("n-coll-body-wrap", closing && "is-closing") }, [
          h("div", { class: "n-coll-body" }, renderChildren(children, ctx)),
        ])
      : null,
  ]);
}

/**
 * @param {TextInputNode} node
 * @param {RenderCtx} ctx
 * @returns {VElement}
 */
function renderTextInput(node, ctx) {
  const entry = fieldState(ctx.state, node.field_id);
  const multiline = node.type === "text_area";
  if (multiline && entry.value === node.value) entry.dirty = false;
  if (!entry.dirty) entry.value = node.value ?? "";
  if (node.masked) ctx.state.masked.add(node.field_id);
  const revealed = ctx.state.revealed.has(node.field_id);
  const hint = node.shortcut_hint?.trim();
  /** @param {HTMLInputElement} el */
  const sync = (el) => {
    if (el.value !== entry.value) el.value = entry.value;
  };
  const error = !node.masked && entry.error;
  return h("label", { class: cx("n-input", error && "has-error") }, [
    node.icon ? icon(node.icon, 14, { class: "n-input-icon" }) : null,
    h(multiline ? "textarea" : "input", {
      class: "n-input-field",
      type: multiline ? undefined : node.masked && !revealed ? "password" : "text",
      placeholder: node.placeholder ?? "",
      autocomplete: node.masked ? "off" : "on",
      autocapitalize: node.masked ? "off" : undefined,
      spellcheck: "false",
      enterkeyhint: node.submit_action ? "go" : undefined,
      "data-field": node.field_id,
      "aria-label": node.placeholder || node.field_id,
      "aria-invalid": error ? "true" : undefined,
      "aria-errormessage": error ? `error-${node.field_id}` : undefined,
      on: {
        input: (/** @type {Event} */ event) => {
          entry.value = /** @type {HTMLInputElement} */ (event.currentTarget).value;
          entry.dirty = true;
          if (entry.error) {
            delete entry.error;
            ctx.requestRender();
          }
          if (node.change_action && !node.masked) {
            const text = entry.value;
            void ctx.dispatch({
              surface_id: node.field_id,
              plugin_id: node.plugin_id ?? "",
              service: node.service ?? "",
              action_id: node.change_action,
              payload: { value: text, text, field_id: node.field_id, fields: { [node.field_id]: text } },
            });
          }
        },
        keydown: (/** @type {KeyboardEvent} */ event) => {
          if (event.key !== "Enter" || event.isComposing || !node.submit_action) return;
          event.preventDefault();
          const text = entry.value;
          if (node.masked) {
            entry.value = "";
            /** @type {HTMLInputElement} */ (event.currentTarget).value = "";
          }
          void ctx.dispatch({
            surface_id: node.field_id,
            plugin_id: node.plugin_id ?? "",
            service: node.service ?? "",
            action_id: node.submit_action,
            payload: { value: text, text, field_id: node.field_id, fields: { [node.field_id]: text } },
          });
        },
      },
      hooks: { create: sync, update: sync },
    }),
    node.masked
      ? h(
          "button",
          {
            type: "button",
            class: "n-input-reveal",
            "aria-label": revealed ? "Hide value" : "Show value",
            title: revealed ? "Hide" : "Show",
            on: {
              mousedown: keepFocus,
              click: (/** @type {MouseEvent} */ event) => {
                event.preventDefault();
                if (revealed) ctx.state.revealed.delete(node.field_id);
                else ctx.state.revealed.add(node.field_id);
                ctx.requestRender();
              },
            },
          },
          icon(revealed ? "eye-off" : "eye", 14),
        )
      : null,
    hint ? h("kbd", { class: "n-kbd" }, hint) : null,
    error ? h("span", { class: "n-input-error", id: `error-${node.field_id}`, role: "alert" }, [
      icon("circle-alert", 13), error,
    ]) : null,
  ]);
}

/**
 * @param {UiNode} node
 * @param {RenderCtx} ctx
 * @returns {VNode}
 */
export function renderControlNode(node, ctx) {
  switch (node.type) {
    case "action_button":
      return renderActionButton(node, ctx);
    case "list_item":
      return renderListItem(node, ctx);
    case "toggle_switch":
      return renderToggle(node, ctx);
    case "collapsible":
      return renderCollapsible(node, ctx);
    case "text_area":
    case "text_input":
      return renderTextInput(node, ctx);
    default:
      return h("span", { class: "n-window-controls", hidden: true });
  }
}
