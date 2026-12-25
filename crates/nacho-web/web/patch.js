/**
 * @typedef {import("./types.js").UiNode} UiNode
 * @typedef {import("./types.js").UiPatchOp} UiPatchOp
 */

/**
 * @param {UiNode} node
 * @returns {string | null}
 */
function nodeId(node) {
  switch (node.type) {
    case "clickable":
    case "scroll":
    case "overlay":
    case "split_pane":
    case "dropdown":
    case "selectable_text":
    case "markdown":
    case "image":
    case "action_button":
    case "list_item":
    case "toggle_switch":
    case "collapsible":
    case "image_gallery":
    case "canvas":
      return node.id;
    case "text_area":
    case "text_input":
    case "composer":
      return node.field_id;
    default:
      return null;
  }
}

/**
 * @param {UiNode[]} list
 * @param {UiPatchOp} op
 * @returns {UiNode[] | null}
 */
function applyInList(list, op) {
  for (let i = list.length - 1; i >= 0; i -= 1) {
    const nextChild = applyPatchOp(list[i], op);
    if (nextChild !== null) {
      const nextList = list.slice();
      nextList[i] = nextChild;
      return nextList;
    }
  }
  return null;
}

/**
 * @param {UiNode} node
 * @param {UiPatchOp} op
 * @returns {UiNode | null}
 */
export function applyPatchOp(node, op) {
  if (op.op === "replace_node_by_id" && nodeId(node) === op.id) {
    return op.node;
  }
  if (op.op === "set_markdown_content" && node.type === "markdown" && node.id === op.id) {
    return {
      ...node,
      content: op.append ? `${node.content}${op.content}` : op.content,
    };
  }
  if (op.op === "set_collapsible_code" && node.type === "collapsible" && node.id === op.id) {
    const prevChildren = Array.isArray(node.children) ? node.children : [];
    for (let i = prevChildren.length - 1; i >= 0; i -= 1) {
      const child = prevChildren[i];
      if (child.type === "code") {
        const nextChildren = prevChildren.slice();
        nextChildren[i] = {
          ...child,
          value: op.append ? `${child.value}${op.value}` : op.value,
        };
        return { ...node, children: nextChildren };
      }
    }
    return {
      ...node,
      children: [...prevChildren, { type: "code", value: op.value, language: null }],
    };
  }
  switch (node.type) {
    case "box":
    case "clickable":
    case "scroll":
    case "overlay":
    case "column":
    case "row":
    case "grid":
    case "card":
    case "collapsible": {
      if (!Array.isArray(node.children)) return null;
      const nextChildren = applyInList(node.children, op);
      return nextChildren === null ? null : { ...node, children: nextChildren };
    }
    case "split_pane": {
      const nextSecond = applyPatchOp(node.second, op);
      if (nextSecond !== null) return { ...node, second: nextSecond };
      const nextFirst = applyPatchOp(node.first, op);
      if (nextFirst !== null) return { ...node, first: nextFirst };
      return null;
    }
    case "composer": {
      if (Array.isArray(node.bottom_right)) {
        const nextRight = applyInList(node.bottom_right, op);
        if (nextRight !== null) return { ...node, bottom_right: nextRight };
      }
      if (Array.isArray(node.bottom_left)) {
        const nextLeft = applyInList(node.bottom_left, op);
        if (nextLeft !== null) return { ...node, bottom_left: nextLeft };
      }
      return null;
    }
    default:
      return null;
  }
}

/**
 * @param {UiNode} root
 * @param {UiPatchOp[]} ops
 * @returns {UiNode | null}
 */
export function applyPatchOps(root, ops) {
  let current = root;
  for (const op of ops) {
    const next = applyPatchOp(current, op);
    if (next === null) return null;
    current = next;
  }
  return current;
}
