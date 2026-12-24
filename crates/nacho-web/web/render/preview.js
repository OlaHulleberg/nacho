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

/** @param {UiNode} node @param {string} id */
function contains(node, id) {
  return Boolean(id && find(node, (child) =>
    ("id" in child && child.id === id) || ("field_id" in child && child.field_id === id) ||
    (child.type === "dropdown" && Boolean(child.items?.some((item) => item.id === id)))));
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
  const source = find(root, (node) => {
    if (node.type === "overlay") return Boolean(node.dismiss && matches(node.dismiss) && contains(node, id));
    if (node.type === "dropdown") return Boolean(node.items?.some((item) => item.active && matches(item))
      && node.items.some((item) => item.id === id && !item.disabled && matches(item) && equal(item.payload ?? null, req.payload)));
    if (node.type === "clickable") return node.id === id && matches(node) && node.style?.action_preview?.kind === "choice";
    if (node.type !== "box" || !node.style?.key) return false;
    const spec = node.style.action_preview;
    return spec?.kind === "navigate" && spec.on.some((m) => m.service === req.service && m.action_id === req.action_id);
  });
  if (source?.type === "overlay") {
    const key = source.id;
    return { key: "overlay:" + key, project: (node) => node.type === "overlay" && node.id === key ? { type: "column" } : undefined };
  }
  if (source?.type === "dropdown") {
    const key = source.id;
    return { key: "dropdown:" + key, project(node) {
      if (node.type !== "dropdown" || node.id !== key) return;
      const chosen = node.items?.find((item) => item.id === id && !item.disabled && matches(item) && equal(item.payload ?? null, req.payload));
      if (!chosen) return;
      return { ...node, label: chosen.label, icon: chosen.icon ?? node.icon, subtitle: null,
        items: node.items?.map((item) => ({ ...item, active: item.id === id })) };
    } };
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
