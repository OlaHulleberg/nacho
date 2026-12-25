import { previewNode } from "./motion.js";

/**
 * @typedef {import("../types.js").UiNode} UiNode
 * @typedef {import("../types.js").UiActionReq} UiActionReq
 * @typedef {{ key: string, project: (node: UiNode) => UiNode | undefined }} Preview
 */

/** @param {UiNode} node @param {(node: UiNode) => boolean} test @returns {UiNode | undefined} */
function find(node, test) {
  if (test(node)) return node;
  if (node.type === "split_pane") return find(node.first, test) ?? find(node.second, test);
  const children = node.type === "composer" ? [...node.bottom_left ?? [], ...node.bottom_right ?? []]
    : "children" in node ? node.children : undefined;
  for (const child of children ?? []) {
    const hit = find(child, test);
    if (hit) return hit;
  }
}

export const SUBMISSION = "submission";

/** @param {import("../types.js").BoxNode} slot @param {UiActionReq} req @returns {Preview | undefined} */
function submissionPreview(slot, req) {
  const spec = slot.style?.submit_preview;
  if (!spec) return;
  const replacement = previewNode(spec, req);
  if (!replacement) return;
  const key = slot.style?.key;
  return { key: SUBMISSION, project(node) {
    if (node.type !== "box" || node.style?.key !== key) return;
    const target = node.style?.submit_preview;
    if (target?.field_id === spec.field_id && target.service === req.service && target.action_id === req.action_id) {
      return replacement;
    }
  } };
}

/** @param {UiNode} node @param {string} id */
function contains(node, id) {
  return Boolean(id && find(node, (child) =>
    ("id" in child && child.id === id) || ("field_id" in child && child.field_id === id) ||
    (child.type === "dropdown" && Boolean(child.items?.some((item) => item.id === id))) ||
    (child.type === "clickable" && Boolean(child.context_menu?.some((item) => item.id === id)))));
}

/** @param {UiNode} root @param {UiActionReq} req */
export function exitKey(root, req) {
  const hit = find(root, (node) => node.type === "box" &&
    Boolean(node.style?.exit?.on?.some((m) => m.service === req.service && m.action_id === req.action_id)) &&
    contains(node, req.surface_id));
  return hit?.type === "box" ? hit.style?.key : undefined;
}

/**
 * @param {UiNode} root
 * @param {UiActionReq} req
 * @param {(a: unknown, b: unknown) => boolean} equal
 * @returns {Preview | undefined}
 */
export function capturePreview(root, req, equal) {
  const id = req.surface_id;
  /** @param {{ service?: string, plugin_id?: string, action_id?: string }} candidate */
  const matches = (candidate) => candidate.service === req.service && candidate.action_id === req.action_id
    && (candidate.plugin_id ?? "") === req.plugin_id;
  /** @type {Preview | undefined} */
  let pending;
  /** @type {UiNode | undefined} */
  let fallback;
  const source = find(root, (node) => {
    if (node.type === "overlay") return Boolean(node.dismiss && matches(node.dismiss) && contains(node, id));
    if (node.type === "dropdown") pending = menuPreview(node, req, equal);
    if (node.type === "box" && node.style?.submit_preview) {
      pending = submissionPreview(node, req);
      if (pending) return true;
    }
    if (node.type === "clickable") return node.id === id && matches(node) && node.style?.action_preview?.kind === "choice";
    if ((node.type === "toggle_switch" || node.type === "list_item") && node.id === id && matches(node)) fallback = node;
    if ((node.type === "box" || node.type === "scroll") && node.style?.key) {
      const spec = node.style.action_preview;
      if (spec?.kind === "navigate") return spec.on.some((m) => m.service === req.service && m.action_id === req.action_id);
      if (spec) pending = groupPreview(node, req, equal);
    }
    return Boolean(pending);
  }) ?? fallback;
  if (pending) return pending;
  if (source?.type === "toggle_switch") {
    const checked = /** @type {{checked?: boolean} | null} */ (req.payload)?.checked;
    if (typeof checked !== "boolean") return;
    return { key: "switch:" + id, project: (node) =>
      node.type === "toggle_switch" && node.id === id && matches(node) ? { ...node, checked } : undefined };
  }
  if (source?.type === "list_item") {
    return { key: JSON.stringify(["list", req.service, req.plugin_id, req.action_id]), project: (node) =>
      node.type === "list_item" && matches(node) && Boolean(node.active) !== (node.id === id) ? { ...node, active: node.id === id } : undefined };
  }
  if (source?.type === "overlay") {
    const key = source.id;
    return { key: "overlay:" + key, project: (node) => node.type === "overlay" && node.id === key ? { type: "column" } : undefined };
  }
  if (source?.type === "clickable" && source.style?.action_preview?.kind === "choice") {
    const group = source.style.action_preview.group;
    const selected = group != null || !source.active;
    return { key: group == null ? "choice:" + id : "group:" + group, project(node) {
      if (node.type !== "clickable" || node.style?.action_preview?.kind !== "choice") return;
      const spec = node.style.action_preview;
      const own = node.id === id;
      if (spec.group === group && (own || group != null) && Boolean(node.active) !== (own && selected)) return spec.alternate;
    } };
  }
  if (source?.type === "box" && source.style?.action_preview?.kind === "navigate") {
    const on = source.style.action_preview.on;
    const key = source.style.key;
    const origin = source.style?.compact_pane?.primary_selection;
    return { key: "navigation:" + key, project(node) {
      if ((node.type === "clickable" || node.type === "list_item")
        && on.some((m) => m.service === node.service && m.action_id === node.action_id)) {
        const active = node.id === id;
        if (Boolean(node.active) === active) return;
        if (node.type === "clickable") return { ...node, active, style: { ...node.style, bg: active ? "card" : undefined } };
        return { ...node, active };
      }
      if (node.type === "box" && node.style?.key === key && node.style?.action_preview?.kind === "navigate"
        && node.style.compact_pane?.primary_selection === origin) return { ...node, children: [node.style.action_preview.placeholder] };
    } };
  }
}

/**
 * @param {import("../types.js").DropdownNode} source
 * @param {UiActionReq} req
 * @param {(a: unknown, b: unknown) => boolean} equal
 * @returns {Preview | undefined}
 */
function menuPreview(source, req, equal) {
  const id = req.surface_id;
  /** @param {import("../types.js").DropdownItem} item */
  const matches = (item) => item.service === req.service && item.action_id === req.action_id && (item.plugin_id ?? "") === req.plugin_id;
  /** @param {import("../types.js").DropdownItem} item */
  const selected = (item) => item.id === id && matches(item) && !item.disabled && equal(item.payload ?? null, req.payload);
  /** @param {import("../types.js").DropdownItem[]} items */
  const selectable = (items) => items.some((item) => item.active && matches(item)) && items.some(selected);
  /** @param {import("../types.js").DropdownItem} item */
  const pinned = (item) => item.pin && "pin-" + item.id === id && item.pin.action_id === req.action_id &&
    item.service === req.service && (item.plugin_id ?? "") === req.plugin_id && equal(item.pin.payload ?? null, req.payload);
  const pin = source.items?.find(pinned);
  const part = pin ? "pin:" + id : selectable(source.items ?? []) ? "main" : selectable(source.side_panel?.items ?? []) ? "side"
    : source.side_panel?.footer_picker?.options?.some(selected) ? "footer" : null;
  if (!part) return;
  /** @param {import("../types.js").DropdownItem} item */
  const mark = (item) => matches(item) ? { ...item, active: item.id === id } : item;
  return { key: "menu:" + source.id + ":" + part, project(node) {
    if (node.type !== "dropdown" || node.id !== source.id) return;
    if (pin) return { ...node, items: node.items?.map((item) =>
      pinned(item) ? { ...item, pin: { ...item.pin, pinned: !pin.pin?.pinned } } : item) };
    if (part === "main") {
      const chosen = node.items?.find(selected);
      if (chosen) return { ...node, label: chosen.label, icon: chosen.icon ?? node.icon, subtitle: null, items: node.items?.map(mark) };
      return;
    }
    const side = node.side_panel;
    if (!side) return;
    if (part === "side" && side.items?.some(selected)) return { ...node, side_panel: { ...side, items: side.items.map(mark) } };
    const footer = side.footer_picker;
    if (part === "footer" && footer?.options?.some(selected)) return { ...node, side_panel: { ...side, footer_picker:
      { ...footer, options: footer.options.map((opt) => ({ ...opt, active: opt.id === id })) } } };
  } };
}

/**
 * @param {import("../types.js").BoxNode | import("../types.js").ScrollNode} source
 * @param {UiActionReq} req
 * @param {(a: unknown, b: unknown) => boolean} equal
 * @returns {Preview | undefined}
 */
function groupPreview(source, req, equal) {
  const key = source.style?.key;
  const spec = source.style?.action_preview;
  const rows = source.children ?? [];
  const id = req.surface_id;
  /** @param {import("../types.js").ActionMatch | undefined} action */
  const actionMatches = (action) => action?.service === req.service && action.action_id === req.action_id;
  if (source.type === "box" && spec?.kind === "replace" && spec.on.some(actionMatches)) {
    return { key: "group-preview:" + key, project: (node) => node.type === "box" && node.style?.key === key
      && node.style?.action_preview?.kind === "replace" ? node.style.action_preview.replacement : undefined };
  }
  /** @param {import("../types.js").ActionButtonNode} item */
  const matches = (item) => item.service === req.service && item.action_id === req.action_id && (item.plugin_id ?? "") === req.plugin_id;
  /** @type {(children: UiNode[]) => UiNode[] | undefined} */
  let apply;
  if (spec?.kind === "segments") {
    if (!find(source, (node) => node.type === "action_button" && node.id === id && matches(node) &&
      !node.disabled && !node.loading && equal(node.payload ?? null, req.payload))) return;
    /** @param {UiNode} item @returns {UiNode} */
    function select(item) {
      if (item.type === "action_button" && spec?.kind === "segments") {
        return { ...item, variant: item.id === id ? spec.selected : spec.unselected };
      }
      if ("children" in item && item.children) return { ...item, children: item.children.map(select) };
      return item;
    }
    apply = (children) => children.some((child) => contains(child, id)) ? children.map(select) : undefined;
  } else if (spec?.kind === "disclosure" && actionMatches(spec.on) && rows[0] && contains(rows[0], id)) {
    apply = (children) => !children[0] ? undefined : spec.expanded ? [children[0]] : [children[0], { type: "spinner", size: 16 }];
  } else if (spec?.kind === "reorder") {
    let from = rows.findIndex((child) => contains(child, id));
    let to = actionMatches(spec.earlier) ? from - 1 : actionMatches(spec.later) ? from + 1 : -1;
    if (!spec.earlier && !spec.later) {
      const payload = /** @type {{ target?: unknown, dragged?: unknown } | null} */ (req.payload);
      if (!payload || payload.target === undefined || payload.dragged === undefined) return;
      const drop = find(source, (item) => item.type === "clickable" && item.id === id && Boolean(item.style?.drop));
      const target = drop?.type === "clickable" ? drop.style?.drop : undefined;
      if (!target || !actionMatches(target) || (target.plugin_id ?? "") !== req.plugin_id || !equal(target.payload, payload?.target)) return;
      to = from;
      from = rows.findIndex((row) => find(row, (child) => child.type === "clickable" &&
        child.style?.drag?.channel === target.channel && equal(child.style.drag.payload, payload?.dragged)));
    }
    /** @param {UiNode | undefined} child */
    const rowKey = (child) => child?.type === "box" || child?.type === "clickable" ? child.style?.key : undefined;
    const start = rowKey(rows[from]);
    const end = rowKey(rows[to]);
    if (!start || !end || from === to) return;
    apply = (children) => {
      if (rowKey(children[from]) !== start || rowKey(children[to]) !== end) return;
      const copy = children.slice();
      copy.splice(to, 0, ...copy.splice(from, 1));
      return copy;
    };
  } else return;
  return { key: "group-preview:" + key, project(node) {
    if ((node.type !== "box" && node.type !== "scroll") || node.style?.key !== key || node.style?.action_preview?.kind !== spec.kind) return;
    if (spec.kind === "disclosure" && node.style.action_preview.kind === "disclosure" && spec.expanded !== node.style.action_preview.expanded) return;
    const children = apply(node.children ?? []);
    if (children) return { ...node, children };
  } };
}
